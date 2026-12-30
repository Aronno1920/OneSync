// Options window: application settings, jobs and groups, and all settings of a job.
//
// Every page consists of groups, and every group of settings. A group is a <fieldset> with its
// title in the border. A setting always shows its name and what it does: the texts `key` and
// `key.about`.

import { button, call, dialog, files, h, icon, invoke, minutes, place, prompt, toast } from './util.js';
import { has, languageCode, languages, loadLanguage, t } from './i18n.js';

/** What the engine sends instead of a stored password. */
export const KEEP = '\u0001unchanged';

const clone = (x) => JSON.parse(JSON.stringify(x));
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// ---------------------------------------------------------------- building blocks

let serial = 0;

/**
 * One setting: a checkbox in front of its name and explanation, other controls to the right of
 * them, or below when `below` is set.
 */
function setting(key, controls, { below } = {}) {
  const id = `setting-${++serial}`;
  const all = [controls].flat(9).filter(Boolean);
  const box = all.find((c) => c.matches('[type=checkbox]'));
  const main = box || all.find((c) => c.matches('input,select'));
  const others = all.filter((c) => c !== box);
  main?.setAttribute('id', id);
  main?.setAttribute('aria-describedby', `${id}-about`);
  others.filter((c) => c !== main && c.matches('input,select')).forEach((c) => c.setAttribute('aria-label', t(key)));
  return h('div', { class: `setting${below ? ' below' : ''}`, 'data-setting': key }, box,
    h('label', { class: 'setting-text', for: main && id },
      h('span', { class: 'setting-title' }, t(key)),
      h('small', { id: `${id}-about` }, t(`${key}.about`))),
    others.length > 0 && h('div', { class: 'setting-control' }, others));
}

const hint = (...text) => h('p', { class: 'hint' }, text);

/** Settings that belong together. Groups with several settings also say what they have in common. */
function group(key, ...rows) {
  const about = has(`${key}.about`) && hint(t(`${key}.about`));
  const id = `group-${++serial}`;
  if (about) about.id = id;
  return h('fieldset', { class: 'group-box', 'data-group': key, 'aria-describedby': about && id }, h('legend', {}, t(key)), about, rows);
}

function checkBox(on, onchange) {
  const i = h('input', { type: 'checkbox', onchange: () => onchange(i.checked) });
  i.checked = on;
  return i;
}

const toggle = (key, obj, name, onchange) => setting(key, checkBox(!!obj[name], (on) => { obj[name] = on; onchange?.(); }));

/** A setting whose few choices are all visible. It is a group of its own. `choices` is [value, key][]. */
function radios(key, obj, name, choices) {
  const id = `radio-${++serial}`;
  const el = group(key, choices.map(([value, label]) => {
    const i = h('input', { type: 'radio', name: id, onchange: () => { obj[name] = value; } });
    i.checked = obj[name] === value;
    return h('label', { class: 'setting' }, i, h('span', { class: 'setting-text' },
      h('span', { class: 'setting-title' }, t(label)), has(`${label}.about`) && h('small', {}, t(`${label}.about`))));
  }));
  el.dataset.setting = key;
  return el;
}

/** Settings that only matter while the one above them, with a checkbox, is switched on. */
function dependent(owner, ...rows) {
  const box = owner.querySelector('input');
  const el = h('div', { class: 'indent' }, rows);
  const update = () => {
    el.classList.toggle('off', !box.checked);
    el.querySelectorAll('input,select,button').forEach((x) => { x.disabled = !box.checked; });
  };
  box.addEventListener('change', update);
  update();
  return [owner, el];
}

/** `options` is [value, label][]. */
function select(obj, name, options, onchange) {
  // Long choices may not fit, so pointing at the list shows the whole text.
  const complete = () => { s.title = options[s.selectedIndex]?.[1] || ''; };
  const s = h('select', { onchange: () => { obj[name] = clone(options[s.selectedIndex][0]); complete(); onchange?.(); } },
    options.map(([, label]) => h('option', {}, label)));
  s.selectedIndex = Math.max(0, options.findIndex(([v]) => same(v, obj[name])));
  complete();
  return s;
}

/** Show another choice of a list, as if it had been so from the start. */
function pick(list, index) {
  list.selectedIndex = index;
  list.title = list.selectedOptions[0].text;
}

function number(obj, name, min, max, onchange) {
  const i = h('input', {
    type: 'number', min, max, value: obj[name],
    onchange: () => {
      const n = Math.round(Number(i.value));
      i.value = obj[name] = Math.min(max, Math.max(min, Number.isFinite(n) ? n : min));
      onchange?.();
    },
  });
  return i;
}

function text(obj, name, props = {}) {
  const i = h('input', { type: 'text', spellcheck: 'false', class: 'wide', value: obj[name], ...props, oninput: () => { obj[name] = i.value; props.oninput?.(); } });
  return i;
}

function password(obj, name) {
  const i = h('input', {
    type: 'password', autocomplete: 'off', class: 'wide',
    placeholder: obj[name] === KEEP ? t('folder.password.stored') : '',
    value: obj[name] === KEEP ? '' : obj[name],
    oninput: () => { obj[name] = i.value; },
  });
  return i;
}

const unit = (key) => h('span', { class: 'unit' }, t(key));

/** One of these numbers, or another one that is set already. `label` puts it into words. */
function among(obj, name, options, label) {
  const all = options.includes(obj[name]) ? options : [...options, obj[name]].sort((a, b) => (a ?? 0) - (b ?? 0));
  return select(obj, name, all.map((n) => [n, label(n)]));
}

/** A period in minutes that can be switched off (null). */
function period(key, obj, name, options, initial) {
  const all = options.includes(obj[name]) || obj[name] === null ? options : [...options, obj[name]].sort((a, b) => a - b);
  const state = { value: obj[name] ?? initial };
  const s = select(state, 'value', all.map((m) => [m, m === 0 ? t('time.immediately') : minutes(m)]), () => { obj[name] = state.value; });
  s.disabled = obj[name] === null;
  return setting(key, [s, checkBox(obj[name] !== null, (on) => { obj[name] = on ? state.value : null; s.disabled = !on; })]);
}

/** A list of terms with their explanations. */
const terms = (rows) => h('dl', { class: 'terms' }, rows.map(([k, v]) => [h('dt', {}, k), h('dd', {}, v)]));

// ---------------------------------------------------------------- filters

const SIDES = ['include', 'exclude'];
// In an exclusion filter, files in subfolders are the same as files.
const APPLY = { include: ['files_and_folders', 'files_in_subfolders', 'files', 'folders'], exclude: ['files_and_folders', 'files', 'folders'] };
const applyOptions = (side) => APPLY[side].map((v) => [v, side === 'include' && v === 'files' ? t('filter.apply.files_included') : t(`filter.apply.${v}`)]);
/** What somebody most likely means who types this pattern. */
const likely = (side, pattern) => (side === 'include' && /[*?]/.test(pattern) ? 'files_in_subfolders' : 'files_and_folders');
const newFilter = () => ({
  pattern: '*', apply_to: 'files_and_folders', on_new: true, on_changed: true, on_deleted: true,
  attributes: { read_only: 'any', archive: 'any', hidden: 'any', system: 'any', compressed: 'any', encrypted: 'any' },
  modified_within_min: null, modified_after: null, modified_before: null, min_size: null, max_size: null,
});
let filterClipboard = [];

/** The effect of each filter in words, and what is wrong with it, from the engine. */
const describe = async (filters, side) => (await call('describe_filters', { filters, including: side === 'include' })) || [];

/** Shows the effect of one filter, or its problem. Returns whether it can be used. */
async function explain(el, filter, side) {
  const [d] = await describe([filter], side);
  if (!d) return false;
  el.className = `effect${d.problem ? ' bad' : ''}`;
  el.replaceChildren(icon(d.problem ? 'warning' : 'info'), h('span', {}, d.problem || d.effect));
  return !d.problem;
}

const localInput = (sec) => {
  const d = new Date(sec * 1000);
  return new Date(d - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
};

/** A criterion that is only stored while it is switched on. */
function optional(key, obj, name, make) {
  const { el, read } = make(obj[name]);
  const c = checkBox(obj[name] !== null, update);
  function update() {
    el.forEach((x) => { x.disabled = !c.checked; });
    obj[name] = c.checked ? read() : null;
  }
  el.forEach((x) => x.addEventListener('change', update));
  update();
  return setting(key, [el, c]);
}

const measured = (units, fallback) => (value) => {
  const start = value ?? fallback;
  const best = [...units].reverse().find(([f]) => start && start % f === 0) || units[0];
  const n = h('input', { type: 'number', min: 0, value: start / best[0] });
  const u = h('select', {}, units.map(([, key]) => h('option', {}, t(key))));
  u.selectedIndex = units.indexOf(best);
  return { el: [n, u], read: () => Math.max(0, Math.round((Number(n.value) || 0) * units[u.selectedIndex][0])) };
};
const size = measured([[1, 'unit.bytes'], [1024, 'unit.kb'], [1048576, 'unit.mb'], [1073741824, 'unit.gb']], 1048576);
const span = measured([[1, 'unit.minutes'], [60, 'unit.hours'], [1440, 'unit.days']], 1440);
const moment = (value) => {
  const i = h('input', { type: 'datetime-local', value: localInput(value ?? Math.floor(Date.now() / 1000)) });
  return { el: [i], read: () => Math.floor(new Date(i.value || Date.now()).getTime() / 1000) };
};

async function editFilter(original, side) {
  const f = clone(original);
  if (!APPLY[side].includes(f.apply_to)) f.apply_to = 'files';
  const effect = h('p', { role: 'status' });
  const attribute = (name) => setting(`filter.attribute.${name}`,
    select(f.attributes, name, ['any', 'set', 'unset'].map((v) => [v, t(`filter.tri.${v}`)])));
  const body = h('div', { class: 'form' },
    group('filter.group.name',
      setting('filter.pattern', text(f, 'pattern', { autofocus: true }), { below: true }),
      setting('filter.apply', select(f, 'apply_to', applyOptions(side)))),
    group('filter.group.change', toggle('filter.on_new', f, 'on_new'), toggle('filter.on_changed', f, 'on_changed'), toggle('filter.on_deleted', f, 'on_deleted')),
    group('filter.group.time',
      optional('filter.within', f, 'modified_within_min', span),
      optional('filter.after', f, 'modified_after', moment),
      optional('filter.before', f, 'modified_before', moment)),
    group('filter.group.size', optional('filter.min_size', f, 'min_size', size), optional('filter.max_size', f, 'max_size', size)),
    group('filter.group.attributes', ['read_only', 'hidden', 'system', 'archive', 'compressed', 'encrypted'].map(attribute)));
  const refresh = () => explain(effect, f, side);
  body.addEventListener('input', refresh);
  body.addEventListener('change', refresh);
  refresh();
  const ok = await dialog(t(`filters.${side}`), body, [[t('button.cancel'), false], [t('button.ok'), true, 'primary']],
    { cls: 'tall', status: effect, before: async (r) => !r || refresh() });
  return ok ? f : null;
}

const EXAMPLES = [
  ['*.tmp', 'files_and_folders', 'filters.example.extension'],
  ['Thumbs.db', 'files_and_folders', 'filters.example.name'],
  ['cache', 'folders', 'filters.example.folder'],
  ['\\Projects\\Old', 'folders', 'filters.example.path'],
  ['\\Photos\\*.jpg', 'files', 'filters.example.path_wildcard'],
  ['Report ?.docx', 'files_and_folders', 'filters.example.character'],
];

/** The two lists as tabs, how they work together, and a check of single paths. */
function filtersPage({ job, view }) {
  view.tab ||= job.include.length && !job.exclude.length ? 'include' : 'exclude';
  view.tried ||= { path: '', kind: 'file' };
  const tabs = SIDES.map((side) => h('button', {
    type: 'button', role: 'tab', class: 'tab', 'data-tab': side, 'aria-controls': 'filter-panel',
    onclick: () => show(side),
    onkeydown: (e) => {
      if (!['ArrowLeft', 'ArrowRight'].includes(e.key)) return;
      e.preventDefault();
      show(SIDES.find((x) => x !== side));
      tabs.find((x) => x.dataset.tab === view.tab).focus();
    },
  }, t(`filters.${side}`), h('span', { class: 'count' })));
  const panel = h('div', { class: 'tab-panel', role: 'tabpanel', id: 'filter-panel', tabindex: '-1' });
  const summary = h('p', { class: 'summary', role: 'status' });
  const verdict = h('p', { class: 'verdict', role: 'status' });

  const show = (side) => {
    view.tab = side;
    drawTabs();
    drawPanel();
  };
  const drawTabs = () => tabs.forEach((tab) => {
    const side = tab.dataset.tab;
    tab.setAttribute('aria-selected', String(view.tab === side));
    tab.tabIndex = view.tab === side ? 0 : -1;
    tab.querySelector('.count').textContent = job[side].length;
  });

  /** After every change of a list. The button that was pressed may be gone, so the box for new rules gets the focus. */
  const changed = () => {
    drawTabs();
    drawList();
    drawSummary();
    test();
    panel.querySelector('.quick').focus();
  };
  const drawSummary = () => {
    const [inc, exc] = [job.include.length, job.exclude.length];
    summary.replaceChildren(icon('filter'), h('span', {}, [
      inc ? t('filters.summary.include', { n: inc }) : exc ? t('filters.summary.no_include') : t('filters.summary.none'),
      exc > 0 && ` ${t('filters.summary.exclude', { n: exc })}`].filter(Boolean)));
  };

  let list;
  let drawn = 0;
  async function drawList() {
    const mine = ++drawn;
    const [side, target] = [view.tab, list];
    const other = SIDES.find((x) => x !== side);
    const rules = job[side];
    const words = rules.length ? await describe(rules, side) : [];
    if (mine !== drawn) return;
    target.replaceChildren(...(rules.length ? rules.map((f, n) => h('div', { class: 'list-row rule' },
      h('div', { class: 'grow' }, h('code', {}, f.pattern),
        h('small', { class: words[n]?.problem ? 'bad' : '' }, words[n]?.problem || words[n]?.effect)),
      button('', async () => { const x = await editFilter(f, side); if (x) { rules[n] = x; changed(); } }, { icon: 'edit', cls: 'flat', title: t('filters.edit') }),
      button('', () => { job[other].push(...rules.splice(n, 1)); changed(); }, { icon: other === 'include' ? 'left' : 'right', cls: 'flat', title: t(`filters.move.${other}`) }),
      button('', () => { rules.splice(n, 1); changed(); }, { icon: 'trash', cls: 'flat', title: t('filters.remove') })))
      : [h('p', { class: 'list-empty' }, t(`filters.${side}.empty`))]));
  }

  function drawPanel() {
    const side = view.tab;
    const draft = { ...newFilter(), pattern: '', apply_to: likely(side, '') };
    let chosen = false;
    const effect = h('p', { class: 'effect', role: 'status' });
    const refresh = () => {
      if (!chosen) {
        draft.apply_to = likely(side, draft.pattern);
        pick(kind, APPLY[side].indexOf(draft.apply_to));
      }
      if (draft.pattern.trim()) return explain(effect, draft, side);
      effect.className = 'effect';
      effect.replaceChildren(icon('info'), h('span', {}, t('filters.add.about')));
      return false;
    };
    const quick = text(draft, 'pattern', {
      placeholder: '*.tmp', class: 'wide quick', 'aria-label': t('filters.add.pattern'), oninput: refresh,
      onkeydown: (e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } },
    });
    const kind = select(draft, 'apply_to', applyOptions(side), () => { chosen = true; refresh(); });
    kind.setAttribute('aria-label', t('filter.apply'));
    const push = (f) => {
      if (job[side].some((x) => same(x, f))) { toast(t('filters.duplicate')); return; }
      job[side].push(f);
      show(side);
      drawSummary();
      test();
      panel.querySelector('.quick').focus();
    };
    const add = async () => {
      quick.focus();
      if (!draft.pattern.trim()) { await explain(effect, draft, side); return; }
      if (await refresh()) push({ ...clone(draft), pattern: draft.pattern.trim() });
    };
    list = h('div', { class: 'list' });
    panel.replaceChildren(
      hint(t(`filters.${side}.about`)),
      h('div', { class: 'add-row' }, quick, kind, button(t('button.add'), add, { icon: 'plus', cls: 'add' }),
        button(t('filters.more'), async () => {
          const pattern = draft.pattern.trim() || '*';
          const x = await editFilter({ ...draft, pattern, apply_to: chosen ? draft.apply_to : likely(side, pattern) }, side);
          if (x) push(x);
        }, { title: t('filters.more.about') })),
      effect,
      list,
      h('div', { class: 'button-row' },
        button(t('filters.copy'), () => { filterClipboard = clone(job[side]); toast(t('filters.copied')); }, { title: t('filters.copy.about'), disabled: !job[side].length }),
        button(t('filters.paste'), () => { job[side].push(...clone(filterClipboard).filter((f) => !job[side].some((x) => same(x, f)))); changed(); }, { title: t('filters.paste.about') })),
      h('details', {}, h('summary', {}, t('filters.examples')),
        h('div', { class: 'list examples' }, EXAMPLES.map(([pattern, apply, key]) => h('button', {
          type: 'button', class: 'list-row', title: t('filters.examples.use'),
          onclick: () => {
            quick.value = draft.pattern = pattern;
            draft.apply_to = side === 'include' && apply === 'files_and_folders' ? likely(side, pattern) : apply;
            pick(kind, APPLY[side].indexOf(draft.apply_to));
            chosen = true;
            refresh();
            quick.focus();
          },
        }, h('code', {}, pattern), h('span', { class: 'grow' }, t(key)))))));
    refresh();
    drawList();
  }

  const folders = job.roots.map((r) => place(r.location));
  let asked = 0;
  async function test() {
    const mine = ++asked;
    const { path, kind } = view.tried;
    let r = null;
    let problem = '';
    if (path.trim()) {
      try {
        r = await invoke('try_filters', { include: job.include, exclude: job.exclude, folders, path, folder: kind === 'folder' });
      } catch (e) { problem = String(e); }
    }
    if (mine !== asked) return;
    verdict.className = `verdict ${r?.verdict || ''}`;
    if (r) verdict.replaceChildren(icon({ in: 'check', out: 'clear', depends: 'question' }[r.verdict]), h('span', {}, h('b', {}, t(`filters.verdict.${r.verdict}`)), ' ', r.why));
    else verdict.replaceChildren(icon('info'), h('span', {}, problem || t('filters.try.empty')));
  }

  show(view.tab);
  drawSummary();
  test();
  return [
    group('filters.rules', summary, h('div', { class: 'tabs', role: 'tablist', 'aria-label': t('page.filters') }, tabs), panel),
    group('filters.try_group', setting('filters.try', [
      text(view.tried, 'path', { oninput: test, placeholder: t('filters.try.example') }),
      select(view.tried, 'kind', ['file', 'folder'].map((v) => [v, t(`filters.try.${v}`)]), test)], { below: true }), verdict),
    group('filters.order', h('ol', { class: 'steps' }, [1, 2, 3, 4].map((n) => h('li', {}, t(`filters.order.${n}`))))),
  ];
}

// ---------------------------------------------------------------- application pages

const VARIABLES = [
  ['%js%', 'job'], ['%jn%', 'id'], ['%ps%', 'profile'], ['%bts%', 'start'], ['%ets%', 'end'], ['%cts%', 'now'],
  ['%ipn%', 'processed'], ['%icn%', 'copied'], ['%bpn%', 'bytes_processed'], ['%bcn%', 'bytes_copied'],
  ['%mbpn% %mbcn%', 'megabytes'], ['%gbpn% %gbcn%', 'gigabytes'], ['%errs%', 'error'], ['%ver%', 'version'], ['%wait%', 'wait'],
];
const commands = (a) => [
  group('actions.commands',
    setting('actions.before', text(a, 'before'), { below: true }),
    setting('actions.after', text(a, 'after'), { below: true }),
    setting('actions.on_error', text(a, 'on_error'), { below: true })),
  group('actions.variables', terms(VARIABLES.map(([k, v]) => [k, t(`variable.${v}`)]))),
];

/** The Windows service. No setting: whatever is chosen here happens at once. */
function serviceGroup() {
  const row = h('div', { class: 'button-row' });
  const box = group('general.service', row);
  box.hidden = true;
  const act = (action) => button(t(action === 'stop' ? 'action.stop' : `service.${action}`), async () => {
    row.querySelectorAll('button').forEach((b) => { b.disabled = true; });
    await call('change_service', { action });
    draw();
  });
  const draw = async () => {
    const s = await call('service_state');
    // Other systems have no such services.
    box.hidden = !s;
    if (!s) return;
    const actions = { missing: ['install'], stopped: ['start', 'remove'], running: ['stop', 'remove'] }[s.state] || [];
    row.replaceChildren(h('span', { class: s.state === 'running' ? 'good' : 'dim', role: 'status' }, t(`service.state.${s.state}`, { account: s.account, folder: s.folder })), ...actions.map(act));
    if (['starting', 'stopping'].includes(s.state)) setTimeout(() => row.isConnected && draw(), 1000);
  };
  draw();
  return box;
}

const APP_PAGES = {
  general: ({ s }) => [
    group('general.localization',
      setting('general.language', select(s, 'language', [['system', t('general.language.system')], ...languages()]))),
    group('general.startup', toggle('general.start_at_logon', s, 'start_at_logon')),
    serviceGroup(),
    group('general.program', toggle('general.close_to_tray', s, 'close_to_tray'), toggle('general.explorer_menu', s, 'explorer_menu')),
    group('general.notifications', toggle('general.notify_failure', s, 'notify_failure'), toggle('general.notify_success', s, 'notify_success')),
  ],
  interface: ({ s }) => [
    radios('interface.theme', s, 'theme', ['system', 'light', 'dark'].map((v) => [v, `theme.${v}`])),
    group('interface.results', toggle('interface.show_root', s, 'show_root_in_path'), toggle('interface.collapse_path', s, 'collapse_path')),
  ],
  log: ({ s }) => [
    group('log.output', dependent(toggle('log.show', s, 'show_log'), setting('log.items', number(s, 'log_items', 50, 10000)))),
    radios('log.level', s, 'log_level', ['verbose', 'brief', 'warning', 'error'].map((v) => [v, `log.level.${v}`])),
  ],
  transfers: ({ s }) => transfersPage(s.transfers),
  actions: ({ s }) => commands(s.actions),
  jobs: jobsPage,
};

/** Choices for a number of which 0 means that the program finds it by itself. */
const amounts = (numbers, label = String) => [[0, t('transfers.automatic')], ...numbers.map((n) => [n, label(n)])];

function transfersPage(x) {
  const { limit } = x;
  const hours = limit.hours ? clone(limit.hours) : { from: 480, to: 1080, weekdays: [] };
  const timed = { on: !!limit.hours };
  const clock = (name) => {
    const two = (n) => String(n).padStart(2, '0');
    const i = h('input', { type: 'time', value: `${two(Math.floor(hours[name] / 60))}:${two(hours[name] % 60)}`,
      onchange: () => { const [a, b] = (i.value || '00:00').split(':').map(Number); hours[name] = a * 60 + b; } });
    return i;
  };
  const period = setting('transfers.limit.hours', [clock('from'), clock('to')]);
  const update = () => { period.hidden = !timed.on; limit.hours = timed.on ? hours : null; };
  update();
  return [
    group('transfers.speed',
      dependent(toggle('transfers.limit', limit, 'on'),
        setting('transfers.limit.rate', [number(limit, 'kb_per_sec', 16, 100000000), unit('unit.kb_per_second')]),
        toggle('transfers.limit.timed', timed, 'on', update), period)),
    group('transfers.how',
      setting('transfers.way', select(x, 'way', ['automatic', 'system', 'parts', 'stream'].map((v) => [v, t(`transfers.way.${v}`)]))),
      setting('transfers.files', select(x, 'files', amounts([1, 2, 4, 8, 16, 32]))),
      setting('transfers.parts', select(x, 'parts', amounts([1, 2, 4, 8, 16]))),
      setting('transfers.part_mb', select(x, 'part_mb', amounts([1, 4, 8, 16, 32, 64], (n) => `${n} ${t('unit.mb')}`)))),
    group('transfers.jobs',
      setting('transfers.together', select(x, 'jobs', amounts([1, 2, 3, 4, 6, 8, 12, 16, 32]))),
      toggle('transfers.queue', x, 'take_turns')),
    group('transfers.locked', toggle('transfers.shadow', x, 'shadow')),
    group('transfers.more', toggle('transfers.resume', x, 'resume'), toggle('transfers.clone', x, 'clone'),
      setting('transfers.cache', select(x, 'cache', [['automatic', t('transfers.automatic')], ['use', t('transfers.cache.use')], ['around', t('transfers.cache.around')]]))),
  ];
}

function jobsPage(d) {  const list = h('div', { class: 'list' });
  const groups = h('div', { class: 'stack wide-gap' });
  const drawJobs = () => list.replaceChildren(...d.order.map((id, n) => {
    const swap = (m) => { [d.order[n], d.order[m]] = [d.order[m], d.order[n]]; drawJobs(); };
    return h('div', { class: 'list-row' }, h('span', { class: 'grow ellipsis' }, d.name(id)),
      button('', () => swap(n - 1), { icon: 'up', cls: 'flat', title: t('jobs.up'), disabled: n === 0 }),
      button('', () => swap(n + 1), { icon: 'down', cls: 'flat', title: t('jobs.down'), disabled: n === d.order.length - 1 }));
  }));
  const drawGroups = () => groups.replaceChildren(...d.groups.map((g, n) => h('div', { class: 'job-group' },
    h('div', { class: 'add-row' }, text(g, 'name', { 'aria-label': t('jobs.group.name') }),
      button(t('jobs.group.remove'), () => { d.groups.splice(n, 1); drawGroups(); }, { icon: 'trash' })),
    h('div', { class: 'columns' }, d.order.map((id) => {
      const c = h('input', { type: 'checkbox', onchange: () => { g.jobs = g.jobs.filter((x) => x !== id); if (c.checked) g.jobs.push(id); } });
      c.checked = g.jobs.includes(id);
      return h('label', { class: 'check' }, c, h('span', { class: 'ellipsis' }, d.name(id)));
    })))));
  drawJobs();
  drawGroups();
  return [
    group('jobs.order', d.order.length ? list : hint(t('jobs.none'))),
    group('jobs.groups', groups,
      h('div', { class: 'button-row' }, button(t('jobs.group.add'), async () => {
        const name = await prompt(t('jobs.group.new'), t('field.name'), t('jobs.group.new_name'));
        if (name) { d.groups.push({ id: '', name, jobs: [] }); drawGroups(); }
      }, { icon: 'plus' }))),
  ];
}

// ---------------------------------------------------------------- job pages

const JOB_PAGES = {
  rules: ({ job }) => {
    let oneWay = job.source !== null;
    const deletions = toggle('rules.deletions', job, 'propagate_deletions');
    const source = select(job, 'source', [[null, t('direction.all_way')], ...job.roots.map((r, i) => [i, t('direction.one_way', { folder: String(i + 1), place: place(r.location) || t('folder.not_set') })])], () => {
      if ((job.source !== null) === oneWay) return;
      // One-way jobs keep extra files in the destination unless deletions are switched on.
      oneWay = job.source !== null;
      job.propagate_deletions = !oneWay;
      deletions.querySelector('input').checked = !oneWay;
    });
    return [
      group('rules.direction', setting('rules.source', source, { below: true })),
      group('rules.propagate', deletions, toggle('rules.modifications', job, 'propagate_modifications')),
      group('rules.comparing', toggle('rules.ignore_dst', job.rules, 'ignore_dst')),
      group('rules.copying', toggle('rules.verify', job.rules, 'verify'), toggle('rules.copy_security', job.rules, 'copy_security'),
        setting('rules.parallel', select(job.rules, 'files', amounts([1, 2, 4, 8, 16, 32])))),
    ];
  },
  automatic: automationPage,
  filters: filtersPage,
  versions: ({ job }) => ['deleted', 'modified'].map((k) => versionsGroup(k, job.versioning[k])),
  handling: ({ job }) => {
    const g = job.handling;
    const table = (key, choices, rows) => group(key, h('table', { class: 'matrix' },
      h('thead', {}, h('tr', {}, h('th', {}, t('handling.situation')), h('th', { title: t('handling.manual.about') }, t('handling.manual')), h('th', { title: t('handling.automatic.about') }, t('handling.automatic')))),
      h('tbody', {}, rows.map((k) => {
        const name = t(`handling.${k}`);
        const choice = (mode) => {
          const s = select(g[k], mode, choices.map((v) => [v, t(`handling.choice.${v}`)]));
          s.setAttribute('aria-label', name);
          return h('td', {}, s);
        };
        return h('tr', { 'data-setting': `handling.${k}` }, h('td', {}, h('span', { class: 'setting-title' }, name), h('small', {}, t(`handling.${k}.about`))), choice('manual'), choice('auto'));
      }))));
    return [
      table('handling.warnings', ['stop', 'alert', 'ignore', 'exclude'], ['questionable', 'deletion', 'substantial_difference', 'mass_deletion', 'other_warning']),
      table('handling.errors', ['stop', 'alert', 'skip', 'auto_retry'], ['device_not_found', 'network', 'access_denied', 'other_error']),
      group('handling.choices', terms(['stop', 'alert', 'ignore', 'exclude', 'skip', 'auto_retry'].map((v) => [t(`handling.choice.${v}`), t(`handling.choice.${v}.about`)]))),
      group('handling.retry',
        setting('handling.retry_count', select(g, 'retry_count', [1, 2, 3, 5, 10, 50, 100].map((n) => [n, String(n)]).concat([[0, t('handling.unlimited')]]))),
        setting('handling.retry_delay', [number(g, 'retry_delay_sec', 0, 86400), unit('unit.seconds')])),
      group('handling.locks',
        dependent(toggle('handling.use_locks', g, 'use_locks'),
          setting('handling.lock_check', [number(g, 'lock_check_sec', 1, 3600), unit('unit.seconds')]),
          setting('handling.lock_max', [number(g, 'lock_max_sec', 1, 86400), unit('unit.seconds')]))),
    ];
  },
  job_actions: ({ job }) => {
    const own = h('div', { class: 'form' }, commands(job.actions));
    const update = () => { own.hidden = job.use_general_actions; };
    update();
    return [group('actions.which', toggle('actions.use_general', job, 'use_general_actions', update)), own];
  },
};

function versionsGroup(kind, p) {
  const about = h('p', { class: 'hint' });
  const folder = setting('versions.folder', [text(p, 'folder'), button(t('button.browse'), async () => {
    const f = await files.open({ directory: true });
    if (f) folder.querySelector('input').value = p.folder = f;
  })], { below: true });
  const limited = p.retention !== 'forever';
  const mode = { v: limited ? Object.keys(p.retention)[0] : 'forever', n: limited ? Object.values(p.retention)[0] : 30 };
  const n = number(mode, 'n', 1, 100000, apply);
  function apply() {
    p.retention = mode.v === 'forever' ? 'forever' : { [mode.v]: mode.n };
    n.hidden = mode.v === 'forever';
  }
  const retention = setting('versions.retention', [n, select(mode, 'v', ['forever', 'days', 'count'].map((v) => [v, t(`versions.retention.${v}`)]), apply)]);
  const update = () => {
    about.textContent = t(`versions.keep.${p.keep}.about`);
    folder.hidden = p.keep !== 'custom';
    retention.hidden = p.keep === 'nowhere' || p.keep === 'recycle_bin';
  };
  const keep = select(p, 'keep', ['sync_folder', 'recycle_bin', 'custom', 'nowhere'].map((v) => [v, t(`versions.keep.${v}`)]), update);
  apply();
  update();
  return group(`versions.${kind}`, setting('versions.keep', keep), about, folder, retention);
}

function automationPage({ job }) {
  const a = job.automation;
  const at = a.at_time ? clone(a.at_time) : { hour: 20, minute: 0, weekdays: [], month_day: null };
  const time = h('input', { type: 'time', value: `${String(at.hour).padStart(2, '0')}:${String(at.minute).padStart(2, '0')}`,
    onchange: () => { const [x, y] = (time.value || '20:00').split(':').map(Number); at.hour = x; at.minute = y; } });
  const when = { v: at.month_day ? 'month' : at.weekdays.length ? 'week' : 'day', d: at.month_day || 1 };
  const days = setting('automatic.weekdays', h('span', { class: 'days' }, [0, 1, 2, 3, 4, 5, 6].map((n) => {
    const c = h('input', { type: 'checkbox', onchange: () => { at.weekdays = at.weekdays.filter((x) => x !== n); if (c.checked) at.weekdays.push(n); } });
    c.checked = at.weekdays.includes(n);
    return h('label', {}, c, t(`day.${n}`));
  })), { below: true });
  const monthDay = setting('automatic.month_day', number(when, 'd', 1, 31, () => { at.month_day = when.d; }));
  const chosen = setting('automatic.time', [time, select(when, 'v', ['day', 'week', 'month'].map((v) => [v, t(`automatic.every.${v}`)]), update)]);
  const timed = { on: !!a.at_time };
  function update() {
    days.hidden = when.v !== 'week';
    monthDay.hidden = when.v !== 'month';
    if (when.v !== 'week') at.weekdays = [];
    at.month_day = when.v === 'month' ? when.d : null;
    a.at_time = timed.on ? at : null;
  }
  update();

  const task = h('div', { class: 'button-row' });
  const drawTask = async () => {
    const exists = await call('task_exists', { job: job.id });
    task.replaceChildren(
      button(exists ? t('automatic.task.remove') : t('automatic.task.create'), async () => { await call('set_task', { job: job.id, on: !exists }); drawTask(); }),
      button(t('automatic.task.open'), () => call('open_task_scheduler')),
      h('span', { class: 'dim' }, exists ? t('automatic.task.exists') : ''));
  };
  drawTask();

  const onChange = period('automatic.on_change', a, 'on_change_min', [0, 1, 2, 5, 10, 30, 60], 1);
  const seconds = (n) => (n % 60 ? t('time.seconds', { n }) : minutes(n / 60));
  const settle = setting('automatic.settle', among(a, 'settle_sec', [1, 2, 3, 5, 10, 15, 30, 60], seconds));
  // Any other choice is a pause itself.
  const drawSettle = () => { settle.hidden = !!a.on_change_min; };
  onChange.addEventListener('change', drawSettle);
  drawSettle();

  return [
    group('automatic.events',
      dependent(onChange, settle,
        setting('automatic.compare', among(a, 'compare_min', [null, 5, 15, 30, 60, 120, 240, 480, 720, 1440], (m) => (m === null ? t('time.never') : minutes(m))))),
      period('automatic.on_idle', a, 'on_idle_min', [1, 5, 10, 15, 30, 60, 120], 10),
      toggle('automatic.on_device', a, 'on_device')),
    group('automatic.times',
      period('automatic.every', a, 'every_min', [1, 5, 10, 15, 30, 60, 120, 240, 480, 720, 1440, 10080, 43200], 60),
      dependent(toggle('automatic.at_time', timed, 'on', update), chosen, days, monthDay)),
    group('automatic.program', toggle('automatic.on_start', a, 'on_start'), toggle('automatic.on_exit', a, 'on_exit')),
    group('automatic.task', task),
  ];
}

// ---------------------------------------------------------------- window

/** What stands in front of the name of each page. */
const PAGE_ICONS = {
  general: 'gear', interface: 'screen', log: 'list', transfers: 'transfer', actions: 'command', jobs: 'layers',
  rules: 'both', automatic: 'clock', filters: 'filter', versions: 'versions', handling: 'warning', job_actions: 'command',
};

/** Show the options. `jobId` selects a job; `page` a page of it; `spot` is where the window was. */
export async function showOptions(profile, jobId, page, view = {}, spot = {}) {
  const d = {
    s: clone(profile.settings),
    order: profile.jobs.map((j) => j.id),
    groups: clone(profile.groups),
    jobs: new Map(profile.jobs.map((j) => [j.id, clone(j)])),
    name: (id) => d.jobs.get(id)?.name || '',
  };
  let base = clone(profile);
  let current = jobId || d.order[0];
  let shown = page || (current ? 'rules' : 'general');

  const nav = h('nav', { class: 'options-nav', 'aria-label': t('options.pages') });
  const body = h('div', { class: 'options-page' });
  const jobSelect = () => {
    const holder = { id: current };
    const s = select(holder, 'id', d.order.map((id) => [id, d.name(id)]), () => { current = holder.id; view = {}; draw(); });
    s.setAttribute('aria-label', t('options.job'));
    return s;
  };
  function draw() {
    const item = (id) => h('button', { type: 'button', 'data-page': id, class: id === shown ? 'active' : '', 'aria-current': id === shown ? 'page' : undefined, title: t(`page.${id}.about`), onclick: () => { shown = id; draw(); } }, icon(PAGE_ICONS[id]), h('span', {}, t(`page.${id}`)));
    nav.replaceChildren(h('h3', {}, t('options.application')), ...Object.keys(APP_PAGES).map(item),
      ...(d.order.length ? [h('h3', {}, t('options.job')), jobSelect(), ...Object.keys(JOB_PAGES).map(item)] : []));
    const app = APP_PAGES[shown];
    body.replaceChildren(h('header', {}, h('h3', { class: 'page-title' }, t(`page.${shown}`)), hint(t(`page.${shown}.about`))),
      ...(app ? app(d) : JOB_PAGES[shown]({ job: d.jobs.get(current), view })).flat(9).filter(Boolean));
    body.scrollTop = 0;
  }
  draw();

  async function save() {
    try {
      if (d.groups.some((g) => !g.name.trim())) throw t('jobs.group.needs_name');
      if (!same(d.s, base.settings)) await invoke('save_settings', { settings: d.s });
      if (!same(d.groups, base.groups)) await invoke('save_groups', { groups: d.groups });
      for (const j of base.jobs) {
        const next = d.jobs.get(j.id);
        // Saving discards the results of an analysis, so leave other jobs alone.
        if (!same(next, j)) await invoke('save_job', { job: next });
      }
      if (!same(d.order, base.jobs.map((j) => j.id))) await invoke('reorder_jobs', { ids: d.order });
      base = await invoke('get_profile');
      d.groups = clone(base.groups);
      return true;
    } catch (e) {
      toast(String(e), 'error');
      return false;
    }
  }
  const result = await dialog(t('options.title'), h('div', { class: 'options' }, nav, body),
    [[t('button.cancel'), null], [t('button.apply'), 'apply'], [t('button.ok'), 'ok', 'primary']],
    { cls: 'large', spot, before: async (r) => {
      if (!r) return true;
      const language = languageCode();
      if (!(await save())) return false;
      await loadLanguage();
      if (r === 'ok' || languageCode() !== language) return true;
      draw();
      return false;
    } });
  // Every text of this window belongs to the old language, so start it afresh.
  if (result === 'apply') await showOptions(base, current, shown, view, spot);
}

// ---------------------------------------------------------------- folder settings

/** Settings of one synchronized folder. Resolves with the changed location or null. */
export async function configureFolder(job, root) {
  const l = clone(root.location);
  const result = h('span', { class: 'grow', role: 'status' });
  const body = [];
  if (l.type === 'removable') {
    const drives = ((await call('drives')) || []).filter((d) => d.serial);
    const known = drives.some((d) => d.serial === l.serial);
    const holder = { serial: l.serial };
    const options = [...(known || !l.serial ? [] : [[l.serial, t('folder.drive.away', { label: l.label || t('folder.drive'), serial: l.serial })]]),
      ...drives.map((d) => {
        const name = `${d.path} ${d.label || t('folder.drive.no_label')}`;
        return [d.serial, d.removable ? name : t('folder.drive.fixed', { name })];
      })];
    if (!l.serial && drives[0]) { l.serial = drives[0].serial; l.label = drives[0].label; holder.serial = l.serial; }
    body.push(group('folder.group.drive',
      setting('folder.drive', options.length ? select(holder, 'serial', options, () => {
        l.serial = holder.serial;
        l.label = drives.find((d) => d.serial === l.serial)?.label ?? l.label;
      }) : h('span', { class: 'bad' }, t('folder.drive.none'))),
      setting('folder.path_on_drive', text(l, 'path', { placeholder: '\\Backup' }), { below: true })));
  } else if (l.type === 'sftp') {
    const key = text(l, 'host_key', { placeholder: 'SHA256:\u2026' });
    const file = text(l, 'key_file');
    body.push(
      group('folder.group.server',
        setting('folder.host', text(l, 'host', { autofocus: true, placeholder: 'server.example.com' }), { below: true }),
        setting('folder.port', number(l, 'port', 1, 65535)),
        setting('folder.remote_path', text(l, 'path', { placeholder: 'backup/documents' }), { below: true })),
      group('folder.group.account', setting('folder.account', text(l, 'login')), setting('folder.secret', password(l, 'password')),
        setting('folder.key_file', [file, button(t('button.browse'), async () => {
          const f = await files.open({});
          if (f) file.value = l.key_file = f;
        })], { below: true })),
      group('folder.group.host_key', setting('folder.host_key', [key, button(t('folder.host_key.ask'), async () => {
        const shown = await call('host_key', { host: l.host, port: l.port });
        if (shown) key.value = l.host_key = shown;
      })], { below: true })));
  } else if (l.type === 'webdav') {
    body.push(
      group('folder.group.server', setting('folder.url', text(l, 'url', { autofocus: true, placeholder: 'https://cloud.example.com/remote.php/dav/files/me/backup' }), { below: true })),
      group('folder.group.account', setting('folder.account', text(l, 'login')), setting('folder.secret', password(l, 'password'))));
  } else if (l.type === 's3') {
    body.push(
      group('folder.group.storage',
        setting('folder.endpoint', text(l, 'endpoint', { autofocus: true, placeholder: 'https://s3.eu-central-1.amazonaws.com' }), { below: true }),
        setting('folder.region', text(l, 'region', { placeholder: 'eu-central-1' })),
        setting('folder.bucket', text(l, 'bucket')),
        setting('folder.prefix', text(l, 'prefix', { placeholder: 'backup/documents' }), { below: true }),
        toggle('folder.path_style', l, 'path_style')),
      group('folder.group.account', setting('folder.access_key', text(l, 'access_key')), setting('folder.secret_key', password(l, 'secret_key'))));
  } else if (l.type === 'onesync') {
    body.push(
      group('folder.group.offer',
        setting('folder.host', text(l, 'host', { autofocus: true, placeholder: 'office-pc' }), { below: true }),
        setting('folder.offer_port', number(l, 'port', 1, 65535)),
        setting('folder.code', password(l, 'code'), { below: true }),
        setting('folder.offered', text(l, 'folder', { placeholder: 'documents' }), { below: true })));
  } else {
    body.push(
      group('folder.group.place', setting('folder.path', text(l, 'path', { autofocus: true }), { below: true }),
        h('details', {}, h('summary', {}, t('folder.variables')), terms([
          ['<date> <time> <datetime> <day> <month> <year>', t('folder.variables.dates')],
          ['<my documents> <my pictures> <my music> <my video> <desktop>', t('folder.variables.own')],
          ['<all documents> <all pictures> <all music> <all video>', t('folder.variables.shared')],
          ['%USERPROFILE%', t('folder.variables.environment')]]))),
      group('folder.group.logon', setting('folder.login', text(l, 'login')), setting('folder.password', password(l, 'password'))));
  }
  body.push(group('folder.group.test', h('div', { class: 'button-row' }, button(t('folder.test'), async () => {
    result.textContent = t('folder.test.running');
    try {
      result.textContent = await invoke('test_location', { job: job.id, root: root.id, location: l });
    } catch (e) {
      result.textContent = String(e);
    }
  }), result)));
  const ok = await dialog(t('folder.title'), h('div', { class: 'form' }, body), [[t('button.cancel'), false], [t('button.ok'), true, 'primary']]);
  return ok ? l : null;
}
