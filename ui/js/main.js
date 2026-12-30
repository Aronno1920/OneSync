// Main window.

import {
  $, ago, button, bytes, call, closeMenu, confirm, dateTime, dialog, duration, files, h, icon, invoke, isLocal, listen,
  menu, minutes, place, prompt, shortPlace, toast,
} from './util.js';
import { list, loadLanguage, ltr, num, t } from './i18n.js';
import { createTable } from './table.js';
import { configureFolder, showOptions } from './options.js';
import { showActivation } from './activation.js';

const S = {
  info: null,
  profile: { jobs: [], groups: [], settings: {} },
  status: new Map(),
  overview: null,
  current: null,
  logAfter: 0,
  /** The setting, not the language it stands for. */
  language: null,
};
const job = () => S.profile.jobs.find((j) => j.id === S.current);
const status = (id = S.current) => S.status.get(id) || { state: 'idle' };
const active = (id) => ['queued', 'analyzing', 'waiting', 'synchronizing', 'checking'].includes(status(id).state);
const anyActive = () => S.profile.jobs.some((j) => active(j.id));

const table = createTable({
  job: () => S.current,
  roots: () => (job()?.roots || []).map((r) => place(r.location)),
  settings: () => S.profile.settings,
  reviewable: () => ['analyzed', 'waiting'].includes(status().state),
  refresh: () => tick(true),
  onselect: () => renderTabs(),
  emptyText: (view) => {
    if (!job()) return [];
    const s = status();
    if (view.find) return [t('empty.not_found', { text: view.find })];
    if (s.state === 'queued') return [icon('clock', 'big'), h('p', {}, s.activity)];
    if (s.background) return [icon('clock', 'big'), h('p', {}, t('empty.background'))];
    if (s.state === 'analyzing') return [t('empty.comparing')];
    if (!S.overview || !S.overview.roots.length) {
      return job().roots.every((r) => place(r.location))
        ? [icon('analyze', 'big'), h('p', {}, t('empty.analyze'))]
        : [icon('folder', 'big'), h('p', {}, t('empty.choose'))];
    }
    if (!S.overview.counts.all) return [icon('check', 'big'), h('p', {}, t('empty.folders'))];
    return [t('empty.list')];
  },
});

// ---------------------------------------------------------------- jobs

function select(id) {
  if (id === S.current) return;
  S.current = id;
  S.overview = null;
  try { localStorage.setItem('job', id || ''); } catch { /* not essential */ }
  Object.assign(table.view, { collection: 'all', find: '', sort: '', descending: false });
  renderAll();
  table.reset();
  tick(true);
}

async function newJob(folder) {
  const j = await call('new_job', { folder: folder || null });
  if (!j) return;
  const name = await prompt(t('job.new'), t('field.name'), j.name);
  if (!name) return;
  j.name = name;
  if ((await call('save_job', { job: j })) === undefined) return;
  await loadProfile();
  select(j.id);
  document.querySelector(`#folders input[data-root="${folder ? 1 : 0}"]`)?.focus();
}

// Changes are saved one after the other, and a run waits for them. Otherwise clicking
// Synchronize right after typing a path could start with the old path.
let saving = Promise.resolve();
function changeJob(change) {
  saving = saving.catch(() => {}).then(() => saveChange(change));
  return saving;
}

async function saveChange(change) {
  const j = JSON.parse(JSON.stringify(job()));
  if (change(j) === false) return false;
  const ok = (await call('save_job', { job: j })) !== undefined;
  await loadProfile();
  // Show what is really stored when saving was refused.
  if (!ok) renderFolders(true);
  return ok;
}

async function renameJob() {
  const name = await prompt(t('job.rename'), t('field.name'), job().name);
  if (name) changeJob((j) => { j.name = name; });
}

async function deleteJob() {
  const j = job();
  if (!(await confirm(t('job.delete'), t('job.delete.question', { name: j.name }), t('job.delete'), true))) return;
  if ((await call('remove_job', { job: j.id })) === undefined) return;
  // A leftover task would only fail.
  if (S.info.windows) await call('set_task', { job: j.id, on: false });
  await loadProfile();
}

async function cloneJob() {
  const id = await call('duplicate_job', { job: S.current });
  if (!id) return;
  await loadProfile();
  select(id);
}

const run = async (sync, id = S.current) => {
  if (!id) return;
  if (freeOver()) { activation(); return; }
  await saving.catch(() => {});
  if (sync && status(id).state === 'analyzed' && status(id).open_messages) {
    await tick(true);
    askForAnswer();
    return;
  }
  await call('start', { job: id, sync });
  tick(true);
};

/** Read what counts as the same, and compare the contents. */
const check = async () => {
  if (freeOver()) { activation(); return; }
  await saving.catch(() => {});
  await call('check', { job: S.current });
  tick(true);
};

/** Lead the user to the question that holds up the synchronization. */
function askForAnswer() {
  const m = document.querySelector('.message.open');
  if (!m) return;
  m.scrollIntoView({ block: 'nearest' });
  m.classList.remove('flash');
  requestAnimationFrame(() => m.classList.add('flash'));
  m.querySelector('.btn.primary')?.focus();
  toast(t('message.answer_first'));
}
const runMany = async (sync, ids) => {
  if (freeOver()) { activation(); return; }
  const problems = await call('start_many', { jobs: ids, sync });
  if (problems?.length) toast(problems.join('\n'), 'error');
  tick(true);
};
const stop = async (id = S.current) => { await call('stop', { job: id }); tick(true); };
const pauseAll = async (on) => { await call('pause_all', { on }); await loadProfile(); tick(true); };
const options = async (page, view) => { await showOptions(S.profile, S.current, page, view); await loadProfile(); tick(true); };

const jobMenu = () => {
  const j = job();
  const busy = active(S.current);
  return [
    { heading: t('menu.group.run') },
    { label: t('action.analyze'), title: t('action.analyze.about'), icon: 'analyze', key: 'Ctrl+A', disabled: !j || busy, action: () => run(false) },
    { label: t('action.synchronize'), title: t('action.synchronize.about'), icon: 'sync', key: 'Ctrl+S', disabled: !j || busy, action: () => run(true) },
    { label: t('action.check'), title: t('action.check.about'), icon: 'check', disabled: !j || busy, action: check },
    busy ? { label: t('action.stop'), title: t('action.stop.about'), icon: 'stop', key: 'Esc', action: () => stop() }
      : { label: t('action.clear'), title: t('action.clear.about'), icon: 'clear', disabled: !j || status().state === 'idle', action: () => stop() },
    '-', { heading: t('menu.group.settings') },
    { label: t('menu.direction'), title: t('rules.source.about'), icon: 'both', disabled: !j || busy, action: () => directionMenu(document.querySelector('.direction') || $('folders')) },
    { label: t('menu.add_folder'), title: t('menu.add_folder.about'), icon: 'plus', disabled: !j || busy, action: addFolder },
    { label: t('menu.filters'), title: t('page.filters.about'), icon: 'filter', disabled: !j, action: () => options('filters') },
    { label: t('menu.job_options'), title: t('menu.job_options.about'), icon: 'gear', key: 'Ctrl+O', disabled: !j, action: () => options('rules') },
    { label: t('menu.history'), title: t('menu.history.about'), icon: 'clock', disabled: !j, action: () => history(S.current) },
    '-', { heading: t('menu.group.manage') },
    { label: t('menu.new_job'), title: t('menu.new_job.about'), icon: 'plus', key: 'Ctrl+N', action: () => newJob() },
    { label: t('menu.rename'), icon: 'edit', key: 'Ctrl+R', disabled: !j || busy, action: renameJob },
    { label: t('menu.duplicate'), title: t('menu.duplicate.about'), disabled: !j, action: cloneJob },
    { label: t('menu.delete'), title: t('menu.delete.about'), icon: 'trash', key: 'Ctrl+D', danger: true, disabled: !j || busy, action: deleteJob },
  ];
};

// ---------------------------------------------------------------- sidebar

const STATE = {
  idle: ['', ''],
  queued: ['clock', 'state.queued'],
  analyzing: ['analyze', 'state.analyzing'],
  analyzed: ['info', 'state.analyzed'],
  waiting: ['question', 'state.waiting'],
  synchronizing: ['sync', 'state.synchronizing'],
  checking: ['analyze', 'state.checking'],
  finished: ['check', 'state.finished'],
  failed: ['error', 'state.failed'],
};
const lastRun = (s) => (s.last_success ? t('state.last', { time: ago(s.last_success) }) : t('state.never'));

/** How far a job has come, from 0 to 1. `null` as long as nobody knows how much there is to do. */
const share = (s) => (!['synchronizing', 'checking'].includes(s.state) ? null
  : s.bytes_total ? s.bytes_done / s.bytes_total : s.files_total ? s.files_done / s.files_total : 0);
const percent = (x) => `${Math.min(100, Math.floor(x * 100))}%`;

/** What changes all the time in the rows of the jobs that are running, by job. */
const running = new Map();
/** Only this is changed several times a second. The rows themselves stay, see below. */
function renderProgress() {
  for (const [id, { fill, bar, text, facts, label }] of running) {
    const s = status(id);
    const x = share(s);
    fill.classList.toggle('busy', x === null && s.state === 'analyzing' && !s.paused);
    fill.style.width = x === null ? '' : `${Math.min(100, x * 100)}%`;
    bar.hidden = x === null && s.state !== 'analyzing';
    if (x === null) bar.removeAttribute('aria-valuenow');
    else bar.setAttribute('aria-valuenow', Math.floor(x * 100));
    text.textContent = x === null ? label : `${label} \u00b7 ${percent(x)}`;
    facts.hidden = x === null;
    facts.textContent = s.rate && !s.paused ? `${ltr(`${bytes(s.rate)}/s`)} \u00b7 ${t('progress.left', { time: duration(s.seconds_left) })}`
      : t('progress.items', { done: s.files_done, n: s.files_total });
    text.parentElement.title = [S.profile.jobs.find((j) => j.id === id)?.name, label, s.activity].filter(Boolean).join('\n');
  }
}

let sidebarShown = '';
function renderSidebar() {
  const { jobs, groups } = S.profile;
  const key = JSON.stringify([S.current, groups, jobs.map((j) => {
    const s = status(j.id);
    return [j.id, j.name, isAutomatic(j), s.state, s.open_messages, !!s.failed, s.paused, s.last_success && ago(s.last_success)];
  })]);
  // Replacing a row between pressing and releasing the mouse button would lose the click.
  if (key === sidebarShown) { renderProgress(); return; }
  sidebarShown = key;
  running.clear();
  const row = (j) => {
    const s = status(j.id);
    const busy = active(j.id);
    let [i, label] = STATE[s.state];
    let cls = s.state;
    if (s.open_messages) [i, label, cls] = ['question', 'state.waiting', 'ask'];
    else if (s.state === 'finished' && s.failed) [i, label, cls] = ['warning', 'state.problems', 'ask'];
    else if (s.paused && active(j.id)) [i, label, cls] = ['pause', 'state.paused', 'ask'];
    label = label && t(label);
    const text = h('small', { class: 'ellipsis' }, label || lastRun(s));
    const fill = h('span', { class: 'fill' });
    const bar = h('span', { class: 'bar', role: 'progressbar', 'aria-label': j.name }, fill);
    const facts = h('small', { class: 'ellipsis' });
    if (busy) running.set(j.id, { fill, bar, text, facts, label });
    return h('div', {
      class: `job${j.id === S.current ? ' active' : ''}${busy ? ' busy' : ''}`,
      role: 'option',
      'data-job': j.id,
      'aria-selected': String(j.id === S.current),
      onclick: () => select(j.id),
      ondblclick: () => options('rules'),
      oncontextmenu: (e) => { e.preventDefault(); select(j.id); menu({ x: e.clientX, y: e.clientY }, jobMenu()); },
    },
    h('span', { class: `state ${cls}`, title: label }, i ? icon(i) : icon('folder')),
    h('span', { class: 'job-text', title: `${j.name}\n${label || lastRun(s)}` }, h('span', { class: 'ellipsis' }, j.name), text, busy && bar, busy && facts),
    busy && button('', (e) => { e.stopPropagation(); stop(j.id); }, { icon: 'stop', cls: 'flat', title: `${t('action.stop')}: ${j.name}` }),
    isAutomatic(j) && h('span', { class: 'auto', title: automationText(j.automation) }, icon('clock')));
  };
  const grouped = new Set(groups.flatMap((g) => g.jobs));
  const out = groups.flatMap((g) => {
    const mine = jobs.filter((j) => g.jobs.includes(j.id));
    return [h('div', { class: 'group' }, h('span', { class: 'ellipsis' }, g.name),
      button('', () => runMany(false, mine.map((j) => j.id)), { icon: 'analyze', cls: 'flat', title: t('menu.analyze_group', { name: g.name }), disabled: !mine.length }),
      button('', () => runMany(true, mine.map((j) => j.id)), { icon: 'sync', cls: 'flat', title: t('menu.sync_group', { name: g.name }), disabled: !mine.length })),
    ...mine.map(row)];
  });
  const rest = jobs.filter((j) => !grouped.has(j.id));
  if (groups.length && rest.length) out.push(h('div', { class: 'group' }, h('span', {}, t('window.other_jobs'))));
  $('jobs').replaceChildren(...out, ...rest.map(row));
  renderProgress();
  $('side-tools').replaceChildren(button('', () => newJob(), { icon: 'plus', cls: 'flat', title: t('job.new'), key: 'Ctrl+N' }));
}

function isAutomatic(j) {
  const a = j.automation;
  return a.on_device || a.on_start || a.on_exit || a.at_time || [a.every_min, a.on_change_min, a.on_idle_min].some((x) => x !== null);
}

function automationText(a) {
  const when = [];
  if (a.on_change_min !== null) when.push(t('runs.on_change'));
  if (a.every_min !== null) when.push(t('runs.every', { time: minutes(a.every_min) }));
  if (a.on_idle_min !== null) when.push(t('runs.on_idle'));
  if (a.on_device) when.push(t('runs.on_device'));
  if (a.on_start) when.push(t('runs.on_start'));
  if (a.on_exit) when.push(t('runs.on_exit'));
  if (a.at_time) when.push(t('runs.at_time', { time: `${String(a.at_time.hour).padStart(2, '0')}:${String(a.at_time.minute).padStart(2, '0')}` }));
  return when.length ? t('runs.automatic', { when: list(when) }) : t('runs.manual');
}

$('jobs').addEventListener('keydown', (e) => {
  const ids = S.profile.jobs.map((j) => j.id);
  const n = ids.indexOf(S.current);
  const to = { ArrowDown: n + 1, ArrowUp: n - 1 }[e.key];
  if (to !== undefined && ids[to]) { select(ids[to]); e.preventDefault(); }
});

// ---------------------------------------------------------------- job header and folders

/** Two folders and the arrows of the program icon. */
function welcomePicture() {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  s.setAttribute('viewBox', '0 0 264 112');
  s.setAttribute('class', 'picture');
  s.setAttribute('aria-hidden', 'true');
  const folder = (x) => `<g transform="translate(${x} 18)"><path d="M0 12a8 8 0 0 1 8-8h20a8 8 0 0 1 6 3l5 7h33a8 8 0 0 1 8 8v44a8 8 0 0 1-8 8H8a8 8 0 0 1-8-8z" fill="var(--accent-hover)"/><rect x="8" y="20" width="64" height="40" rx="4" fill="#fff"/><path d="M16 30h34M16 38h44M16 46h26" stroke="var(--line-control)" stroke-width="3" stroke-linecap="round"/><path d="M0 36a7 7 0 0 1 7-7h66a7 7 0 0 1 7 7v30a8 8 0 0 1-8 8H8a8 8 0 0 1-8-8z" fill="var(--accent)"/></g>`;
  s.innerHTML = `${folder(4)}${folder(180)}<path d="M102 46h36V36l22 16-22 16V58h-36z" fill="var(--text)" transform="translate(1 -10)"/><path d="M162 72h-36V62l-22 16 22 16V84h36z" fill="var(--amber)" transform="translate(-1 -4)"/>`;
  return s;
}

function renderHead() {
  const j = job();
  document.body.classList.toggle('no-job', !j);
  if (!j) {
    $('job-head').replaceChildren(h('div', { class: 'welcome' },
      welcomePicture(),
      h('h1', {}, t('welcome.title')),
      h('p', {}, t('welcome.text')),
      button(t('welcome.create'), () => newJob(), { icon: 'plus', cls: 'primary' }),
      h('div', { class: 'steps-row' }, [['analyze', 'action.analyze'], ['sync', 'action.synchronize']].map(([i, key]) => h('div', { class: 'step' }, icon(i),
        h('div', {}, h('b', {}, t(key)), h('small', {}, t(`${key}.about`))))))));
    return;
  }
  const filters = j.include.length + j.exclude.length;
  const chip = (label, page, i) => button(label, () => options(page), { icon: i, cls: 'flat chip', title: `${label}\n${t(`page.${page}.about`)}` });
  $('job-head').replaceChildren(
    h('h1', { class: 'ellipsis', title: t('window.rename_hint'), ondblclick: renameJob }, j.name),
    chip(automationText(j.automation), 'automatic', 'clock'),
    chip(filters ? t('window.filters', { n: filters }) : t('window.no_filters'), 'filters', 'filter'),
    h('span', { class: 'grow' }),
    button(t('options.title'), () => options('rules'), { icon: 'gear', key: 'Ctrl+O', title: t('menu.job_options.about') }));
}

async function browse(n) {
  const path = await files.open({ directory: true, title: t('folder.choose', { folder: String(n + 1) }) });
  if (path) setPath(n, path);
}

const setPath = (n, path) => changeJob((j) => {
  if (j.roots[n].location.path === path.trim()) return false;
  j.roots[n].location.path = path.trim();
});

const addFolder = () => changeJob((j) => {
  j.roots.push({ id: '', location: { type: 'folder', path: '', login: '', password: '' } });
});

const removeFolder = (n) => changeJob((j) => {
  j.roots.splice(n, 1);
  if (j.source === n) j.source = null;
  else if (j.source > n) j.source -= 1;
});

/** Kinds of places, and what each of them has to say about itself. */
const PLACES = {
  folder: { path: '', login: '', password: '' },
  removable: { path: '\\', serial: '', label: '' },
  sftp: { host: '', port: 22, path: '', login: '', password: '', key_file: '', host_key: '' },
  webdav: { url: '', login: '', password: '' },
  s3: { endpoint: '', region: '', bucket: '', prefix: '', access_key: '', secret_key: '', path_style: false },
  onesync: { host: '', port: 4820, folder: '', code: '' },
};

async function setType(n, type) {
  const root = JSON.parse(JSON.stringify(job().roots[n]));
  root.location = { type, ...PLACES[type] };
  if (type !== 'folder') {
    const l = await configureFolder(job(), root);
    if (!l) { renderFolders(true); return; }
    root.location = l;
  }
  changeJob((j) => { j.roots[n] = root; });
}

async function configure(n) {
  const l = await configureFolder(job(), job().roots[n]);
  if (l) changeJob((j) => { j.roots[n].location = l; });
}

function directionMenu(at) {
  const j = job();
  const set = (source) => () => changeJob((x) => {
    if (x.source === source) return false;
    // One-way jobs keep extra files in the destination unless deletions are switched on.
    if ((x.source === null) !== (source === null)) x.propagate_deletions = source === null;
    x.source = source;
  });
  menu(at, [
    { heading: t('rules.direction') },
    { label: t('direction.all_way'), icon: 'both', checked: j.source === null, action: set(null) },
    ...j.roots.map((r, i) => ({
      label: t('direction.one_way', { folder: String(i + 1), place: shortPlace(place(r.location)) || t('folder.not_set') }),
      checked: j.source === i,
      action: set(i),
    })),
    '-', { heading: t('rules.propagate') },
    { label: t('rules.deletions'), title: t('rules.deletions.about'), checked: j.propagate_deletions, action: () => changeJob((x) => { x.propagate_deletions = !x.propagate_deletions; }) },
    { label: t('rules.modifications'), title: t('rules.modifications.about'), checked: j.propagate_modifications, action: () => changeJob((x) => { x.propagate_modifications = !x.propagate_modifications; }) },
  ]);
}

let foldersShown = '';
function renderFolders(force) {
  const j = job();
  const busy = active(S.current);
  // Once the job is finished, nothing is left "to copy".
  const planned = ['queued', 'analyzed', 'waiting', 'synchronizing'].includes(status().state);
  const key = JSON.stringify([j?.id, j?.roots, j?.source, j?.propagate_deletions, j?.propagate_modifications, busy, planned,
    S.overview?.incoming, S.overview?.outgoing]);
  if (key === foldersShown && !force) return;
  // Do not replace a path while it is being typed.
  const focus = $('folders').contains(document.activeElement) ? document.activeElement.dataset?.root : undefined;
  if (focus !== undefined && !force && document.activeElement.value !== document.activeElement.defaultValue) return;
  foldersShown = key;
  if (!j) { $('folders').replaceChildren(); return; }

  const card = (r, n) => {
    const l = r.location;
    // The address of a server consists of several fields, which have a window of their own.
    const typed = isLocal(l);
    const input = h('input', {
      type: 'text', value: typed ? l.path : place(l), spellcheck: 'false', 'data-root': n, disabled: busy, readonly: !typed,
      onclick: () => typed || configure(n),
      'aria-label': t('folder.number', { folder: String(n + 1) }),
      placeholder: l.type === 'removable' ? t('folder.path_on_drive') : typed ? t('folder.path.placeholder') : t('folder.not_set'),
      oninput: () => renderActions(),
      onchange: () => typed && setPath(n, input.value),
      onkeydown: (e) => {
        if (e.key === 'Escape') { input.value = input.defaultValue; renderActions(); }
        if (e.key === 'Escape' || e.key === 'Enter') input.blur();
      },
    });
    input.defaultValue = input.value;
    const type = h('select', { 'aria-label': t('folder.type', { folder: String(n + 1) }), title: `${t(`folder.type.${l.type}`)}\n${t('folder.type.about')}`, disabled: busy, onchange: () => setType(n, type.value), value: l.type },
      Object.keys(PLACES).map((v) => h('option', { value: v }, t(`folder.type.${v}`))));
    const o = S.overview;
    // The words where there is room for them, otherwise only the size.
    const volume = (cls, key, size) => size > 0 && h('span', { class: cls, title: t(key, { size: bytes(size) }) }, icon(cls === 'in' ? 'down' : 'trash', 'tiny'),
      h('span', { class: 'long ellipsis' }, t(key, { size: bytes(size) })), h('span', { class: 'short' }, bytes(size)));
    const flow = planned && o ? [volume('in', 'folder.incoming', o.incoming[n]), volume('out', 'folder.outgoing', o.outgoing[n])] : null;
    return h('div', { class: `card${j.source === n ? ' source' : ''}` },
      h('div', { class: 'card-top' }, h('b', { class: 'badge' }, n + 1), type,
        j.source === n && h('span', { class: 'tag', title: t('folder.source.about') }, t('folder.source')),
        l.type === 'removable' && h('span', { class: 'dim ellipsis' }, l.label || l.serial),
        h('span', { class: 'grow' }), h('span', { class: 'flow' }, flow),
        j.roots.length > 2 && button('', () => removeFolder(n), { icon: 'clear', cls: 'flat', title: t('folder.remove'), disabled: busy })),
      h('div', { class: 'card-path' }, input,
        l.type === 'folder' && button(t('button.browse'), () => browse(n), { icon: 'folder', cls: 'browse', title: t('button.browse'), disabled: busy }),
        button('', () => configure(n), { icon: 'gear', title: t('folder.title'), disabled: busy }),
        typed && button('', () => call('reveal', { job: j.id, root: n, item: null }), { icon: 'open', title: t('folder.open'), disabled: !place(l) })));
  };
  const arrow = j.source === null ? 'both' : j.roots.length === 2 && j.source === 1 ? 'left' : 'right';
  const off = list([!j.propagate_deletions && t('direction.no_deletions'), !j.propagate_modifications && t('direction.no_changes')].filter(Boolean));
  const direction = h('button', { type: 'button', class: 'direction', disabled: busy, title: t('rules.source.about'), onclick: (e) => directionMenu(e.currentTarget) },
    icon(arrow, 'big'), h('span', {}, j.source === null ? t('direction.short.all_way') : j.roots.length === 2 ? t('direction.short.one_way') : t('direction.short.one_way_from', { folder: String(j.source + 1) })), h('small', {}, off));
  const cards = j.roots.map(card);
  $('folders').className = j.roots.length === 2 ? 'pair' : 'many';
  $('folders').replaceChildren(...(j.roots.length === 2 ? [cards[0], direction, cards[1]] : [direction, h('div', { class: 'cards' }, cards)]));
  if (focus !== undefined) document.querySelector(`#folders input[data-root="${focus}"]`)?.focus();
}

// ---------------------------------------------------------------- actions, messages and tabs

let actionsShown = '';
function renderActions() {
  const j = job();
  const s = status();
  const busy = active(S.current);
  // What is typed counts at once, although it is saved only when the box is left.
  const typed = [...document.querySelectorAll('#folders input[data-root]')];
  const ready = j && (typed.length === j.roots.length ? typed.every((i) => i.value.trim()) : j.roots.every((r) => place(r.location)));
  const plan = S.overview?.counts || {};
  const results = !!S.overview?.roots.length;
  const text = {
    idle: results ? t('error.stopped') : lastRun(s),
    queued: t('state.queued'),
    analyzing: s.open_messages ? t('state.waiting') : t('state.analyzing'),
    analyzed: t('state.plan', { n: plan.new || 0, changed: plan.changed || 0, deleted: plan.deleted || 0 }),
    waiting: t('state.waiting'),
    synchronizing: s.open_messages ? t('state.waiting') : t('state.synchronizing'),
    checking: t('state.checking'),
    finished: s.failed ? t('run.problems', { n: s.failed })
      : S.overview?.undecided ? t('run.unresolved', { n: S.overview.undecided }) : t('run.success'),
    failed: t('state.stopped_by_problem'),
  }[s.state];
  const key = JSON.stringify([S.current, s.state, s.paused, ready, text, S.info?.paused]);
  if (key === actionsShown) return;
  actionsShown = key;
  $('actions').replaceChildren(...[
    button(t('action.analyze'), () => run(false), { icon: 'analyze', disabled: busy || !ready, title: t('action.analyze.about'), key: 'Ctrl+A', cls: s.state === 'analyzed' ? '' : 'primary' }),
    button(t('action.synchronize'), () => run(true), { icon: 'sync', disabled: busy || !ready, title: s.state === 'analyzed' ? t('action.synchronize.plan') : t('action.synchronize.about'), key: 'Ctrl+S', cls: s.state === 'analyzed' ? 'primary' : '' }),
    busy && s.state !== 'waiting' && button(s.paused ? t('action.resume') : t('action.pause'), () => call('pause', { job: S.current, on: !s.paused }).then(() => tick(true)), { icon: s.paused ? 'play' : 'pause', title: s.paused ? t('action.resume.about') : t('action.pause.about') }),
    busy ? button(t('action.stop'), () => stop(), { icon: 'stop', key: 'Esc', title: t('action.stop.about') })
      : (s.state !== 'idle' || results || S.overview?.messages.length > 0) && button(t('action.clear'), () => stop(), { icon: 'clear', title: t('action.clear.about') }),
    h('span', { class: `state-text ellipsis ${s.failed || s.state === 'failed' ? 'bad' : s.state}`, title: text }, text),
    S.info?.paused && h('span', { class: 'paused-note' }, icon('pause'), t('log.all_paused'), button(t('menu.resume_all'), () => pauseAll(false))),
  ].filter(Boolean));
}

const choiceKey = (c) => (c === 'stop' && status().state === 'analyzed' ? 'choice.discard' : `choice.${c}`);
let messagesShown = '';
function renderMessages() {
  const all = S.overview?.messages || [];
  const key = JSON.stringify([S.current, all, status().state]);
  if (key === messagesShown) return;
  messagesShown = key;
  const open = all.filter((m) => m.choices.length && !m.answer);
  const notes = all.filter((m) => !m.choices.length || m.answer);
  const line = (m) => {
    const again = { v: false };
    const waiting = m.choices.length > 0 && !m.answer;
    const reply = async (choice, e) => {
      // One answer is enough; the message changes with the next update.
      e.currentTarget.closest('.message').querySelectorAll('button,input').forEach((b) => { b.disabled = true; });
      await call('answer', { job: S.current, message: m.id, choice, forAll: again.v });
      messagesShown = '';
      tick(true);
    };
    return h('div', { class: `message ${waiting ? 'open' : m.level}` },
      icon(waiting ? 'question' : m.level === 'error' ? 'error' : m.level === 'warning' ? 'warning' : 'info'),
      h('span', { class: 'grow' }, m.text, m.answer && h('span', { class: 'dim' }, ` \u2013 ${t(`choice.${m.answer}`)}`)),
      m.collection && button(t('message.show_items'), () => { table.setView({ collection: m.collection, find: '' }); renderTabs(true); }, { cls: 'flat' }),
      waiting && (m.choices.includes('retry') || m.choices.includes('skip')) && h('label', { class: 'check', title: t('message.for_all.about') },
        h('input', { type: 'checkbox', onchange: (e) => { again.v = e.target.checked; } }), t('message.for_all')),
      waiting && m.choices.map((c, i) => button(t(choiceKey(c)), (e) => reply(c, e), { cls: i === 0 ? 'primary' : '', title: t(`${choiceKey(c)}.about`) })));
  };
  $('messages').replaceChildren(...open.map(line), ...notes.slice(-50).map(line));
}

const TABS = ['new', 'changed', 'deleted', 'questionable', 'overridden', 'failed', 'unchanged', 'excluded', 'all'];
let find;
let tabsShown = '';
function renderTabs(force) {
  const counts = S.overview?.counts || {};
  const n = table.selected.size;
  const key = JSON.stringify([S.current, counts, table.view.collection, n, status().state]);
  if (key === tabsShown && !force) return;
  tabsShown = key;
  if (!find) {
    let timer;
    find = h('input', { type: 'search', placeholder: t('find.placeholder'), 'aria-label': t('menu.find'), title: t('find.about'), spellcheck: 'false',
      oninput: () => { clearTimeout(timer); timer = setTimeout(() => table.setView({ find: find.value }), 200); },
      onkeydown: (e) => { if (e.key === 'Escape') { find.value = ''; table.setView({ find: '' }); table.focus(); e.stopPropagation(); } } });
  }
  if (document.activeElement !== find) find.value = table.view.find;
  const tabs = TABS.filter((id) => !['questionable', 'overridden', 'failed', 'excluded'].includes(id) || counts[id] || table.view.collection === id)
    .map((id) => h('button', {
      type: 'button', role: 'tab', class: `tab ${id}`, 'data-tab': id, title: t(`tab.${id}.about`), 'aria-selected': String(table.view.collection === id),
      onclick: () => { table.setView({ collection: id }); renderTabs(); },
    }, t(`tab.${id}`), h('span', { class: 'count' }, num(counts[id] || 0))));
  const tools = n > 0 && h('div', { class: 'selection' }, h('span', {}, t('table.selected', { n })),
    ...table.choices().map((c) => button('', c.action, { icon: c.icon, title: c.label, disabled: c.disabled, cls: `flat${c.danger ? ' danger' : ''}` })));
  const bar = $('tabs');
  // Keep the search box in place, so that it does not lose the cursor.
  if (!bar.contains(find)) bar.replaceChildren(h('div', { role: 'tablist', class: 'tablist' }), h('span', { class: 'grow' }), h('div', { class: 'tools' }), find);
  bar.querySelector('.tablist').replaceChildren(...tabs);
  bar.querySelector('.tools').replaceChildren(...(tools ? [tools] : []));
}

function renderFooter() {
  const s = status();
  const f = $('footer');
  f.hidden = !active(S.current) || s.state === 'waiting';
  if (f.hidden) return;
  if (s.state === 'queued') {
    f.replaceChildren(h('div', { class: 'facts' }, h('span', { class: 'grow ellipsis', title: s.activity }, s.activity),
      s.paused && h('span', { class: 'bad' }, t('state.paused'))));
    return;
  }
  const parts = [];
  const x = share(s);
  if (s.state === 'analyzing') {
    parts.push(h('span', {}, t('progress.read', { n: s.scanned })));
  } else {
    parts.push(h('b', {}, percent(x)),
      h('span', {}, t('progress.items', { done: s.files_done, n: s.files_total })),
      h('span', {}, t('progress.volume', { done: bytes(s.bytes_done), total: bytes(s.bytes_total) })));
    if (s.paused) parts.push(h('span', { class: 'bad' }, t('state.paused')));
    else if (s.rate) parts.push(h('span', {}, ltr(`${bytes(s.rate)}/s`)), h('span', {}, t('progress.left', { time: duration(s.seconds_left) })));
    if (s.failed) parts.push(h('span', { class: 'bad' }, t('progress.failed', { n: s.failed })));
  }
  const fill = h('div', { class: `fill${x === null ? ' busy' : ''}` });
  if (x !== null) fill.style.width = `${Math.min(100, x * 100)}%`;
  f.replaceChildren(h('div', { class: 'facts' }, parts, h('span', { class: 'grow ellipsis dim', title: s.activity }, s.activity)),
    h('div', { class: 'bar', role: 'progressbar', 'aria-valuenow': x === null ? undefined : Math.floor(x * 100) }, fill));
}

// ---------------------------------------------------------------- log

const logLines = h('div', { class: 'log-lines', tabindex: '0' });
let logBuilt = 0;
function buildLog() {
  logBuilt++;
  S.logAfter = 0;
  logLines.replaceChildren();
  $('log').replaceChildren(h('div', { class: 'log-head' }, h('span', {}, t('window.log')), h('span', { class: 'grow' }),
    button(t('log.open'), () => call('open_log'), { cls: 'flat', title: t('log.open.about') }),
    button(t('log.clear'), async () => { await call('clear_log'); logLines.replaceChildren(); }, { cls: 'flat', title: t('log.clear.about') }),
    button('', () => toggleLog(), { icon: 'chevron', cls: 'flat', title: t('log.hide') })), logLines);
}

/** How a line begins: [12/27/2026 11:42 PM], as on the console and in the text editor (see log.rs). */
function logTime(ms) {
  const d = new Date(ms), two = (n) => String(n).padStart(2, '0');
  return `[${two(d.getMonth() + 1)}/${two(d.getDate())}/${d.getFullYear()} ${two(d.getHours() % 12 || 12)}:${two(d.getMinutes())} ${d.getHours() < 12 ? 'AM' : 'PM'}]`;
}

/** The newest line is at the top. */
async function updateLog() {
  if (!S.profile.settings.show_log) return;
  const built = logBuilt;
  const all = await call('log_since', { after: S.logAfter });
  // Meanwhile, another call may have brought the same lines, or the language may have changed.
  const lines = built === logBuilt ? all?.filter((l) => l.id > S.logAfter) : null;
  if (!lines?.length) return;
  const stick = logLines.scrollTop < 8;
  S.logAfter = lines[lines.length - 1].id;
  logLines.prepend(...lines.reverse().map((l) => h('div', { class: `log-line ${l.level}` }, h('time', {}, logTime(l.time)), h('span', {}, l.text))));
  while (logLines.childElementCount > S.profile.settings.log_items) logLines.lastChild.remove();
  if (stick) logLines.scrollTop = 0;
}

async function saveSettings(change) {
  const settings = JSON.parse(JSON.stringify(S.profile.settings));
  change(settings);
  await call('save_settings', { settings });
  await loadProfile();
}
const toggleLog = () => saveSettings((s) => { s.show_log = !s.show_log; });

// ---------------------------------------------------------------- reports

async function history(id) {
  const runs = await call('history', { job: id || null });
  if (!runs) return;
  const name = id ? t('history.job', { name: S.profile.jobs.find((j) => j.id === id)?.name }) : t('history.all');
  dialog(name, runs.length ? h('table', { class: 'report' },
    h('thead', {}, h('tr', {}, ['history.started', !id && 'history.name', 'history.duration', 'history.by', 'history.copied', 'history.volume', 'history.result'].filter(Boolean).map((k) => h('th', {}, t(k))))),
    h('tbody', {}, runs.map((r) => h('tr', {},
      h('td', { class: 'nowrap' }, dateTime(r.started * 1000)), !id && h('td', {}, r.job_name),
      h('td', { class: 'nowrap' }, duration(r.finished - r.started)), h('td', {}, r.automatic ? t('history.by.automatic') : t('history.by.user')),
      h('td', { class: 'right' }, num(r.files_copied)), h('td', { class: 'right nowrap' }, bytes(r.bytes_copied)),
      h('td', { class: r.success ? 'good' : 'bad' }, h('span', { class: 'result' }, icon(r.success ? 'check' : 'error'), r.summary))))))
    : h('p', { class: 'hint' }, t('history.empty')), [[t('button.close'), true, 'primary']], { cls: 'wide' });
}

async function statistics() {
  const all = await call('statistics');
  if (!all) return;
  const row = (key, f) => h('tr', {}, h('td', {}, t(key)), all.map(([, x]) => h('td', { class: 'right' }, f(x))));
  dialog(t('statistics.title'), h('table', { class: 'report' },
    h('thead', {}, h('tr', {}, h('th', {}), all.map(([label]) => h('th', { class: 'right' }, label)))),
    h('tbody', {}, row('statistics.runs', (x) => num(x.runs)), row('statistics.items', (x) => num(x.files_processed)),
      row('statistics.items_copied', (x) => num(x.files_copied)), row('statistics.volume', (x) => bytes(x.bytes_processed)),
      row('statistics.volume_copied', (x) => bytes(x.bytes_copied)))), [[t('button.close'), true, 'primary']]);
}

const about = () => dialog(t('menu.about'), [
  h('div', { class: 'about-head' }, h('img', { src: 'icon.png', alt: '' }),
    h('div', {}, h('b', {}, `OneSync ${S.info.pro ? 'Pro ' : ''}${S.info.version}`), !S.info.pro && h('span', { class: 'dim' }, editionText()))),
  h('p', {}, t('about.text')),
  h('p', {}, t('about.developer', { company: S.info.company })),
  h('dl', { class: 'terms' }, h('dt', {}, t('about.settings')), h('dd', { class: 'selectable' }, S.info.data_dir), h('dt', {}, t('window.log')), h('dd', { class: 'selectable' }, S.info.log_file)),
], [[t('button.close'), true, 'primary']], { cls: 'small' });

/** The free edition has reached its end, so that no job starts any more. */
const freeOver = () => !S.info.pro && S.info.days_left === 0;
const editionText = () => (freeOver() ? t('edition.over') : t('edition.left', { n: S.info.days_left }));
let asking = false;
async function activation() {
  if (asking) return;
  asking = true;
  try { if (await showActivation(S.info.company)) await loadProfile(); } finally { asking = false; }
}
/** Without being asked, but not on top of something that the user is doing. */
const remind = () => { if (freeOver() && !document.querySelector('dialog[open]')) activation(); };

const fileType = () => [{ name: t('export.file_type'), extensions: ['onesync'] }];
async function exportTo(what, name) {
  const path = await files.save({ defaultPath: `${name.replace(/[\\/:*?"<>|]/g, '_')}.onesync`, filters: fileType() });
  if (path && (await call('export', { what, job: S.current, path })) !== undefined) toast(t('export.done'));
}
async function importFrom(replaceJob) {
  const path = await files.open({ filters: fileType() });
  if (path && (await call('import', { path, replaceJob: replaceJob || null })) !== undefined) {
    await loadProfile();
    if (!S.current && S.profile.jobs.length) select(S.profile.jobs[0].id);
    toast(t('import.done'));
  }
}

async function exit() {
  if (await call('exit_app', { force: false })) return;
  if (await confirm(t('exit.title'), t('exit.question'), t('exit.confirm'), true)) {
    call('exit_app', { force: true });
  }
}

// ---------------------------------------------------------------- menu bar

const ids = () => S.profile.jobs.map((j) => j.id);
const groupItems = (key, sync) => S.profile.groups.map((g) => ({
  label: t(key, { name: g.name }), icon: sync ? 'sync' : 'analyze', disabled: !g.jobs.length, action: () => runMany(sync, g.jobs),
}));
const MENUS = {
  'menu.file': () => [
    { heading: t('menu.group.all_jobs') },
    { label: t('menu.analyze_all'), title: t('action.analyze.about'), icon: 'analyze', disabled: !ids().length, action: () => runMany(false, ids()) },
    { label: t('menu.sync_all'), title: t('action.synchronize.about'), icon: 'sync', disabled: !ids().length, action: () => runMany(true, ids()) },
    { label: t('menu.stop_all'), icon: 'stop', disabled: !anyActive(), action: () => call('stop_all') },
    { label: S.info.paused ? t('menu.resume_all') : t('menu.pause_all'), title: t('menu.pause_all.about'), icon: S.info.paused ? 'play' : 'pause', action: () => pauseAll(!S.info.paused) },
    ...(S.profile.groups.length ? ['-', { heading: t('jobs.groups') }, ...groupItems('menu.analyze_group', false), ...groupItems('menu.sync_group', true)] : []),
    '-', { heading: t('menu.group.transfer') },
    { label: t('menu.export_job'), title: t('menu.export.about'), disabled: !job(), action: () => exportTo('job', job().name) },
    { label: t('menu.export_all'), title: t('menu.export.about'), action: () => exportTo('profile', t('export.profile_name')) },
    { label: t('menu.export_settings'), title: t('menu.export.about'), action: () => exportTo('application', t('export.settings_name')) },
    { label: t('menu.import'), title: t('menu.import.about'), action: () => importFrom() },
    '-',
    { label: t('menu.hide'), title: t('menu.hide.about'), key: 'Ctrl+M', action: () => call('hide_window') },
    { label: t('menu.exit'), action: exit },
  ],
  'menu.edit': () => [
    { heading: t('menu.group.selection') },
    { label: t('menu.select_all'), key: 'Ctrl+Shift+A', action: table.selectAll },
    { label: t('menu.select_none'), action: table.selectNone },
    { label: t('menu.invert'), action: table.invert },
    '-', { heading: t('menu.group.selected') }, ...table.choices(),
    '-', { label: t('menu.find'), title: t('find.about'), icon: 'analyze', key: 'Ctrl+F', action: () => find?.focus() },
  ],
  'menu.view': () => [
    { heading: t('window.log') },
    { label: t('log.show'), title: t('log.show.about'), checked: S.profile.settings.show_log, action: toggleLog },
    { label: t('log.open'), title: t('log.open.about'), action: () => call('open_log') },
    '-', { heading: t('interface.theme') },
    ...['system', 'light', 'dark'].map((v) => ({
      label: t(`theme.${v}`), checked: S.profile.settings.theme === v, action: () => saveSettings((s) => { s.theme = v; }),
    })),
    '-', { heading: t('menu.group.sort') },
    ...[['', 'column.folder_order'], ['name', 'column.name'], ['size', 'column.size'], ['time', 'column.time'], ['direction', 'column.direction'], ['status', 'column.change']].map(([v, key]) => ({
      label: t(key), checked: table.view.sort === v, action: () => table.setView({ sort: v, descending: v === 'size' || v === 'time' }),
    })),
    '-', { label: t('menu.refresh'), title: t('menu.refresh.about'), key: 'F5', action: () => refreshAll() },
  ],
  'menu.job': jobMenu,
  'menu.tools': () => [
    { heading: t('menu.group.settings') },
    { label: t('menu.options'), title: t('page.general.about'), icon: 'gear', action: () => options('general') },
    { label: t('menu.jobs_and_groups'), title: t('page.jobs.about'), action: () => options('jobs') },
    '-', { heading: t('menu.group.reports') },
    { label: t('menu.history'), title: t('menu.history_all.about'), icon: 'clock', action: () => history() },
    { label: t('menu.statistics'), title: t('menu.statistics.about'), action: statistics },
    ...(S.info.windows ? ['-', { label: t('automatic.task'), title: t('automatic.task.about'), action: () => call('open_task_scheduler') }] : []),
  ],
  'menu.help': () => [
    { label: t('menu.guide'), icon: 'question', key: 'F1', action: () => call('open_help') },
    '-', { label: t('menu.activation'), title: t('menu.activation.about'), icon: 'key', action: activation },
    '-', { label: t('menu.about'), icon: 'info', action: about },
  ],
};

function buildMenuBar() {
  let openName = null;
  const open = (name, el) => {
    menu(el, MENUS[name](), () => { openName = null; el.classList.remove('open'); });
    openName = name;
    el.classList.add('open');
  };
  $('menubar').replaceChildren(...Object.keys(MENUS).map((name) => {
    const el = h('button', {
      type: 'button', role: 'menuitem', 'aria-haspopup': 'true', 'data-menu': name,
      onpointerdown: (e) => { el.dataset.was = openName === name ? '1' : ''; e.preventDefault(); },
      onclick: () => { if (!el.dataset.was) open(name, el); el.dataset.was = ''; },
      onpointerenter: () => { if (openName && openName !== name) open(name, el); },
    }, t(name));
    return el;
  }), h('button', { type: 'button', id: 'edition', class: 'ellipsis', onclick: activation }));
}

/** At the end of the menu bar: how long the free edition still works. */
function renderEdition() {
  const el = $('edition');
  el.hidden = S.info.pro;
  el.classList.toggle('over', freeOver());
  el.textContent = editionText();
  el.title = `${editionText()}\n${t('menu.activation.about')}`;
}

// ---------------------------------------------------------------- language

/** Build everything afresh in the language that is set now. */
async function useLanguage() {
  closeMenu();
  await loadLanguage();
  sidebarShown = foldersShown = actionsShown = messagesShown = tabsShown = '';
  find = null;
  $('tabs').replaceChildren();
  buildMenuBar();
  buildLog();
  // Messages and notes come from the engine and are fetched again.
  S.overview = null;
}

// ---------------------------------------------------------------- keeping up to date

function renderAll() {
  renderSidebar();
  renderHead();
  renderFolders(true);
  renderActions();
  renderMessages();
  renderTabs(true);
  renderFooter();
}

/** The colors in tokens.css are either light or dark. "Like Windows" is one of them, and may change at any time. */
const windowsDark = matchMedia('(prefers-color-scheme: dark)');
function applyTheme() {
  const { theme } = S.profile.settings;
  document.documentElement.dataset.theme = theme === 'system' ? (windowsDark.matches ? 'dark' : 'light') : theme;
  colorWindow();
}
windowsDark.addEventListener('change', applyTheme);

let windowColor = '';
/** Give the window itself the color of the page. Otherwise it could flash white when it appears. */
function colorWindow() {
  const color = getComputedStyle(document.body).backgroundColor;
  if (color === windowColor) return;
  windowColor = color;
  call('color_window', { rgb: color.match(/\d+/g).slice(0, 3).map(Number) });
}

async function loadProfile() {
  const [profile, info] = await Promise.all([call('get_profile'), call('info')]);
  if (!profile || !info) return;
  const was = S.profile.jobs.findIndex((j) => j.id === S.current);
  S.profile = profile;
  S.info = info;
  if (S.language !== profile.settings.language) {
    S.language = profile.settings.language;
    await useLanguage();
    renderAll();
    tick(true);
  }
  if (!job()) {
    // The shown job was deleted, or the first one was added: go to its neighbour.
    const next = profile.jobs[Math.max(was, 0)] || profile.jobs[profile.jobs.length - 1];
    if (next) select(next.id);
    else if (S.current) { S.current = null; S.overview = null; table.reset(); }
  }
  applyTheme();
  $('log').hidden = !profile.settings.show_log;
  renderEdition();
  renderSidebar();
  renderHead();
  renderFolders();
  renderActions();
  table.render();
  updateLog();
}

let busyTick = false;
let again = false;
let timer = 0;
/** Fetch the state of all jobs and redraw what changed. */
async function tick(now) {
  if (busyTick) { again = true; return; }
  if (!now && timer) return;
  busyTick = true;
  clearTimeout(timer);
  timer = 0;
  try {
    const all = await call('status_all');
    if (all) S.status = new Map(all.map((s) => [s.job, s]));
    const s = status();
    if (S.current && (!S.overview || S.overview.revision !== s.revision)) {
      const id = S.current;
      const o = await call('overview', { job: id });
      if (id === S.current && o) {
        S.overview = o;
        if (!o.roots.length) table.reset();
        else table.refresh();
      }
    }
    renderSidebar();
    renderFolders();
    renderActions();
    renderMessages();
    renderTabs();
    renderFooter();
    await updateLog();
  } finally {
    busyTick = false;
  }
  if (again) { again = false; tick(true); return; }
  if (anyActive()) timer = setTimeout(() => { timer = 0; tick(true); }, 400);
}

let soon = 0;
const later = () => { soon ||= setTimeout(() => { soon = 0; tick(true); }, 120); };

async function refreshAll() {
  S.overview = null;
  await loadProfile();
  tick(true);
}

// ---------------------------------------------------------------- keyboard and events

addEventListener('keydown', (e) => {
  if (document.querySelector('dialog[open]')) return;
  const typing = e.target.matches?.('input:not([type=checkbox]),select,textarea');
  const k = e.key.toLowerCase();
  const act = (f) => { e.preventDefault(); closeMenu(); f(); };
  if (e.key === 'F5') return act(refreshAll);
  if (e.key === 'F1') return act(() => call('open_help'));
  if (e.key === 'Escape' && !typing && active(S.current)) return act(() => stop());
  if (!e.ctrlKey || e.altKey) return undefined;
  if (k === 'f') return act(() => find?.focus());
  if (k === 'o') return act(() => options());
  if (k === 'm') return act(() => call('hide_window'));
  if (k === 'n') return act(() => newJob());
  if (k === 's') return act(() => { if (!active(S.current)) run(true); });
  if (k === 'p') return e.preventDefault();
  if (typing) return undefined;
  if (k === 'a') return act(e.shiftKey ? table.selectAll : () => { if (!active(S.current)) run(false); });
  if (k === 'd') return act(() => { if (job() && !active(S.current)) deleteJob(); });
  if (k === 'r') return act(() => { if (job() && !active(S.current)) renameJob(); });
  return undefined;
});
addEventListener('contextmenu', (e) => { if (!e.target.matches?.('input,.selectable,.log-lines *')) e.preventDefault(); });

/** What the command line or the Explorer menu asks for, now or while the page was loading. */
async function openRequest() {
  const { job: id, folder } = await invoke('take_request').catch(() => ({}));
  if (S.profile.jobs.some((j) => j.id === id)) select(id);
  if (folder) newJob(folder);
}

async function start() {
  await loadProfile();
  let last = null;
  try { last = localStorage.getItem('job'); } catch { /* not essential */ }
  const first = S.profile.jobs.find((j) => j.id === last) || S.profile.jobs[0];
  if (first) select(first.id);
  else renderAll();
  await listen('engine', ({ payload }) => {
    if (payload.event === 'profile') loadProfile();
    if (payload.event === 'free_over') loadProfile().then(remind);
    later();
  });
  await listen('request', openRequest);
  await listen('exit-requested', exit);
  // Relative times such as "5 minutes ago".
  setInterval(() => tick(true), 30000);
  // The days of the free edition.
  setInterval(loadProfile, 3600000);
  tick(true);
  openRequest();
  remind();
}
start();
