// All pages of the options, saving and cancelling, direction, a third folder, job management,
// reports, export and import.
import { existsSync, readFileSync } from 'node:fs';

export default async ({ root, ev, shot, key, type, click, drag, sleep, waitFor, ok, text, errors, ready, setFolder, createJob, openOptions, showPage, dialogClosed, control, CHECKBOX, set }) => {
  const [A, B, C] = ['A', 'B', 'C'].map((d) => `${root}\\${d}`);
  const profile = () => JSON.parse(readFileSync(`${root}\\data\\settings.json`, 'utf8'));
  const opened = () => waitFor(`document.querySelector('dialog[open]')`);
  const second = () => waitFor(`document.querySelectorAll('dialog[open]').length === 2`);

  await ready(); await createJob('Documents', A, B);

  console.log('-- every page');
  await click('#job-head button', 'Options'); await opened();
  const pages = await ev(`[...document.querySelectorAll('.options-nav button')].map((b) => [b.dataset.page, b.textContent])`);
  ok('all pages are there', pages.map(([id]) => id).join() === 'general,interface,log,transfers,actions,jobs,rules,automatic,filters,versions,handling,job_actions', pages.join());
  for (const [n, [id, name]] of pages.entries()) {
    await showPage(id); await shot(`${20 + n}-${id}`);
    // Every control sits in a group, and has a name and an explanation.
    const wrong = await ev(`(() => {
      const page = document.querySelector('.options-page'), wrong = [], abouts = new Map();
      const seen = (e) => e.getClientRects().length > 0;
      if (page.querySelector('.page-title').textContent !== ${JSON.stringify(name)} || !page.querySelector('header .hint').textContent) wrong.push('title');
      const groups = [...page.querySelectorAll('.group-box')].filter(seen);
      if (!groups.length) wrong.push('no groups');
      for (const g of groups) {
        // A border all the way round, and the title in it at the top left.
        const title = g.firstElementChild, css = getComputedStyle(g), [box, at] = [g, title].map((e) => e.getBoundingClientRect());
        if (g.tagName !== 'FIELDSET' || title.tagName !== 'LEGEND' || !title.textContent.trim()) wrong.push('no title: ' + g.dataset.group);
        if (['Top', 'Right', 'Bottom', 'Left'].some((s) => css['border' + s + 'Style'] !== 'solid' || css['border' + s + 'Width'] !== '1px')) wrong.push('no border: ' + g.dataset.group);
        if (Math.abs(at.top - box.top) > 1 || at.left - box.left > 20 || at.height < 12) wrong.push('title not in the border: ' + g.dataset.group);
        if (Math.abs(box.left - groups[0].getBoundingClientRect().left) > 1 || Math.abs(box.width - groups[0].getBoundingClientRect().width) > 1) wrong.push('not aligned: ' + g.dataset.group);
        if (g.querySelectorAll('[data-setting]').length > 1 && !(g.querySelector(':scope > .hint')?.textContent.length > 12)) wrong.push('several settings without a common explanation: ' + g.dataset.group);
      }
      for (const c of [...page.querySelectorAll('input,select')].filter(seen)) if (!c.closest('.group-box')) wrong.push('outside a group: ' + c.outerHTML.slice(0, 80));
      for (const c of page.querySelectorAll('.setting > input')) if (c.getBoundingClientRect().right > c.nextElementSibling.getBoundingClientRect().left) wrong.push('checkbox not in front: ' + c.outerHTML.slice(0, 80));
      for (const r of page.querySelectorAll('[data-setting]')) {
        // Radio buttons are a group of their own, and its title is the name of the setting.
        const own = r.tagName === 'FIELDSET';
        const title = r.querySelector(own ? 'legend' : '.setting-title')?.textContent.trim(), about = r.querySelector(own ? '.hint' : 'small')?.textContent.trim();
        if (!title || !about || about.length < 12 || about === title) wrong.push(r.dataset.setting + ': ' + title + ' / ' + about);
        const key = r.closest('.group-box').dataset.group + about;
        if (abouts.has(key)) wrong.push('repeated: ' + about);
        abouts.set(key, 1);
        const c = own ? r : r.querySelector('input,select');
        if (c && (own || c.id) && document.getElementById(c.getAttribute('aria-describedby'))?.textContent.trim() !== about) wrong.push('not linked: ' + r.dataset.setting);
      }
      if (page.scrollWidth > page.clientWidth) wrong.push('wider than the page');
      return wrong.join('; ');
    })()`);
    ok(`${name}: grouped, named and explained`, !wrong, wrong);
  }

  console.log('-- settings on several pages, saved together');
  await showPage('rules'); await set(control('rules.verify'), true);
  await showPage('automatic'); await set(control('automatic.every', CHECKBOX), true);
  await showPage('versions'); await set(control('versions.retention', 'select'), 'Synchronizations');
  await showPage('jobs'); await click('.options-page button', 'Add group'); await second();
  await type('Nightly'); await key('Enter'); await sleep(300);
  await ev(`document.querySelector('dialog[open] .options-page .columns input[type=checkbox]').click()`);
  await showPage('log'); ok('100 lines in the window at first', (await ev(`${control('log.items')}.value`)) === '100');
  await set(control('log.items'), '777'); await set(control('log.level'), 'Errors only');
  const usable = () => ev(`!${control('log.items')}.disabled`);
  await set(control('log.show'), false); const without = await usable(); await set(control('log.show'), true);
  ok('what depends on a checkbox can only be changed while it is on', !without && await usable());
  await showPage('interface'); await set(control('interface.theme'), 'Dark');
  await click('dialog[open] footer button', 'OK'); await dialogClosed(); await shot('41-dark');
  let p = profile(), j = p.jobs[0];
  ok('rules', j.rules.verify === true);
  ok('timer', j.automation.every_min === 60);
  ok('lines and detail of the log', p.settings.log_items === 777 && p.settings.log_level === 'error', JSON.stringify(p.settings));
  ok('old versions', j.versioning.deleted.retention.count === 30, JSON.stringify(j.versioning.deleted));
  ok('group', p.groups.length === 1 && p.groups[0].name === 'Nightly' && p.groups[0].jobs[0] === j.id && (await text('#jobs')).includes('Nightly'));
  ok('theme', p.settings.theme === 'dark' && await ev('document.documentElement.dataset.theme') === 'dark');
  ok('summary next to the job name', (await text('#job-head')).includes('every 1 hour') && (await text('#job-head')).includes('No filters'), await text('#job-head'));
  await openOptions('rules'); await shot('41-dark-options'); await set(control('rules.verify'), false); await key('Escape'); await dialogClosed();
  ok('Escape changes nothing', profile().jobs[0].rules.verify === true);

  console.log('-- moving the options');
  const at = () => ev(`(() => { const r = document.querySelector('dialog[open]').getBoundingClientRect(); return [r.left, r.top, innerWidth - r.right, innerHeight - r.bottom].map(Math.round); })()`);
  const title = 'dialog[open] form > header h2';
  await openOptions('general'); await sleep(200);
  const middle = await at();
  ok('in the middle at first', Math.abs(middle[0] - middle[2]) <= 1 && Math.abs(middle[1] - middle[3]) <= 1, middle.join());
  await drag(title, -120, 40); await shot('41-moved');
  const moved = await at();
  ok('the title moves them', moved[0] === middle[0] - 120 && moved[1] === middle[1] + 40 && moved[2] === middle[2] + 120, `${middle} -> ${moved}`);
  await click('dialog[open] footer button', 'Apply'); await sleep(600);
  ok('they stay there after Apply', (await at()).join() === moved.join(), (await at()).join());
  await drag(title, -5000, -5000); await sleep(100);
  const corner = await ev(`(() => { const r = document.querySelector('dialog[open]').getBoundingClientRect(); return [Math.round(r.right), Math.round(r.top)]; })()`);
  ok('the title cannot leave the window', corner.join() === '120,0', corner.join());
  await click('dialog[open] form > header button'); await dialogClosed();
  await openOptions('general'); await sleep(200);
  ok('in the middle again next time', (await at()).join() === middle.join(), (await at()).join());
  await key('Escape'); await dialogClosed();

  console.log('-- direction');
  await click('.direction'); await click('.menu-item', 'One-way from 1'); await sleep(500);
  j = profile().jobs[0]; ok('one-way, deletions off at first', j.source === 0 && j.propagate_deletions === false);
  await click('.direction'); await click('.menu-item', 'Deletions'); await sleep(400); ok('deletions on', profile().jobs[0].propagate_deletions === true);
  await click('.direction'); await click('.menu-item', 'All-way'); await sleep(400); ok('all-way again', profile().jobs[0].source === null);

  console.log('-- third folder');
  await click('#menubar button', 'Job'); await click('.menu-item', 'Add folder'); await sleep(500); await setFolder(2, C);
  await click('#actions button', 'Synchronize'); await sleep(300);
  for (let i = 0; i < 5 && !(await text('.state-text')).startsWith('Finished'); i++) { if (await ev(`!!document.querySelector('.message.open')`)) await click('.message.open button.primary'); await sleep(700); }
  await shot('42-three-folders');
  ok('all three folders are the same', existsSync(`${C}\\Projects\\photo.jpg`) && existsSync(`${C}\\Docs\\only-b.txt`) && existsSync(`${B}\\Docs\\readme.txt`), await text('.state-text'));

  console.log('-- duplicate, rename, delete');
  await click('#menubar button', 'Job'); await click('.menu-item', 'Duplicate'); await sleep(600);
  ok('duplicate, without a schedule', (await text('#job-head h1')) === 'Documents (copy)' && profile().jobs[1].automation.every_min === null, await text('#job-head h1'));
  await key('r', 'ctrl'); await opened(); await type('Second'); await key('Enter'); await dialogClosed();
  ok('renamed', profile().jobs[1].name === 'Second');
  await key('d', 'ctrl'); await opened(); await click('dialog[open] footer button', 'Delete job'); await sleep(600);
  ok('deleted, files stay, the other job is shown', profile().jobs.length === 1 && existsSync(`${C}\\Projects\\photo.jpg`) && (await text('#job-head h1')) === 'Documents');

  console.log('-- reports, folder settings, export and import');
  for (const [menu, item, name] of [['Tools', 'History', '43-history'], ['Tools', 'Usage statistics', '44-statistics'], ['Help', 'About', '45-about']]) {
    await click('#menubar button', menu); await click('.menu-item', item); await opened(); await sleep(250); await shot(name);
    ok(item, (await text('dialog[open] .dialog-body')).length > 20); await key('Escape'); await dialogClosed();
  }
  await click('#folders .card button', 'Folder settings'); await opened(); await click('dialog[open] button', 'Test'); await sleep(800);
  ok('folder test', (await text('dialog[open]')).includes('Connected. The folder contains'), await text('dialog[open]')); await key('Escape'); await dialogClosed();
  const file = JSON.stringify(`${root}\\data\\x.onesync`), id = JSON.stringify(profile().jobs[0].id);
  await ev(`window.__TAURI__.core.invoke('export', { what: 'job', job: ${id}, path: ${file} })`);
  await ev(`window.__TAURI__.core.invoke('import', { path: ${file}, replaceJob: null })`); await sleep(500);
  p = profile(); ok('imported as another job', p.jobs.length === 2 && p.jobs[0].id !== p.jobs[1].id && p.jobs[0].roots[0].id !== p.jobs[1].roots[0].id);
  ok('no error message', (await errors()) === '', await errors());
};
