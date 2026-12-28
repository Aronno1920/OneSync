// Results table. Only visible rows exist, so its size does not depend on the number of items.

import { $, bytes, call, dateTime, h, icon, menu, shortPlace, toast } from './util.js';
import { t } from './i18n.js';

const ROW = 26;
const PAGE = 200;

const COPY = (root) => ({ do: 'copy_from', root });
const NOTHING = { do: 'nothing' };
const DELETE = { do: 'delete_all' };

const STATUS = { new: 'plus', changed: 'edit', deleted: 'trash', unchanged: 'equal', excluded: 'filter' };
const SIDE = { modified: 'side.modified', new: 'side.new', deleted: 'side.deleted' };
const COLUMN = { status: 'column.change', name: 'column.name', size: 'column.size', time: 'column.time', direction: 'column.direction' };

/** `app` gives access to the current job, its roots and settings. */
export function createTable(app) {
  const view = { collection: 'all', find: '', sort: '', descending: false };
  let revision = -1;
  let total = 0;
  let pages = new Map();
  let loading = new Set();
  let epoch = 0;
  const selected = new Set();
  let anchor = null;
  let cursor = null;

  const head = h('div', { class: 'thead', role: 'row' });
  const spacer = h('div', { class: 'spacer' });
  const layer = h('div', { class: 'rows' });
  const empty = h('div', { class: 'empty' });
  const scroll = h('div', { class: 'scroll', tabindex: '0', role: 'grid', 'aria-multiselectable': 'true' }, spacer, layer);
  $('table').append(head, scroll, empty);

  const count = () => app.roots().length;
  const two = () => count() === 2;
  const rootName = (i) => app.roots()[i] || t('folder.number', { folder: String(i + 1) });

  // ------------------------------------------------------------ loading

  function reset() {
    epoch++;
    pages = new Map();
    loading = new Set();
    revision = -1;
    total = 0;
    selected.clear();
    anchor = cursor = null;
    scroll.scrollTop = 0;
    render();
    app.onselect();
  }

  /** Keep showing the old rows until new ones arrive. */
  function refresh() {
    epoch++;
    loading = new Set();
    for (const p of pages.values()) p.stale = true;
    load();
  }

  async function fetchPage(p) {
    const job = app.job();
    if (!job || loading.has(p)) return;
    loading.add(p);
    const mine = epoch;
    const r = await call('page', { job, view, offset: p * PAGE, limit: PAGE });
    if (mine !== epoch) return;
    loading.delete(p);
    if (!r) return;
    if (r.revision !== revision || r.total !== total) {
      revision = r.revision;
      total = r.total;
      for (const k of pages.keys()) if (k * PAGE >= total) pages.delete(k);
    }
    pages.set(p, { rows: r.rows });
    render();
  }

  const visible = () => {
    const first = Math.max(0, Math.floor(scroll.scrollTop / ROW) - 6);
    const last = Math.min(Math.max(total, 1), first + Math.ceil(scroll.clientHeight / ROW) + 14);
    return [first, last];
  };

  function load() {
    const [first, last] = visible();
    for (let p = Math.floor(first / PAGE); p <= Math.floor((last - 1) / PAGE); p++) {
      if (!pages.has(p) || pages.get(p).stale) fetchPage(p);
    }
  }

  const rowAt = (n) => pages.get(Math.floor(n / PAGE))?.rows[n % PAGE];

  // ------------------------------------------------------------ drawing

  function renderHead() {
    scroll.setAttribute('aria-label', t('window.results'));
    const cell = (sort, cls = '') => h('button', {
      type: 'button',
      class: `th ${cls}`,
      title: t('column.sort', { column: t(COLUMN[sort]) }),
      onclick: () => sortBy(sort),
    }, h('span', { class: 'ellipsis' }, sort === 'status' ? '' : t(COLUMN[sort])), view.sort === sort && icon(view.descending ? 'down' : 'up', 'tiny'));
    const side = (i) => h('div', { class: 'th side', title: rootName(i) },
      h('b', { class: 'badge' }, i + 1), h('span', { class: 'ellipsis' }, shortPlace(rootName(i))),
      // With more folders there is only room for the names. The View menu sorts as well.
      two() && h('span', { class: 'sorts' }, cell('size'), cell('time')));
    const dir = cell('direction', 'center');
    head.replaceChildren(cell('status', 'center'), cell('name'));
    if (two()) head.append(side(0), dir, side(1));
    else head.append(dir, ...app.roots().map((_, i) => side(i)));
    $('table').style.setProperty('--sides', two()
      ? 'minmax(190px,1fr) 100px minmax(190px,1fr)'
      : `100px repeat(${Math.max(count(), 1)}, minmax(190px,1fr))`);
    $('table').style.setProperty('--least', two() ? '0' : `${44 + 200 + 100 + 190 * count()}px`);
  }

  function renderSide(r, i) {
    const s = r.sides[i];
    const state = SIDE[s.state] ? t(SIDE[s.state]) : '';
    const target = r.targets.includes(i) && r.action.do !== 'nothing';
    const news = s.present && state && r.status !== 'unchanged';
    return h('div', { class: `td side ${news ? s.state : s.present ? '' : s.state}${target ? ' target' : ''}`, title: state || undefined },
      s.present
        ? [h('span', { class: 'size' }, r.folder ? t('side.folder') : bytes(s.size)), h('span', { class: 'time' }, r.folder ? '' : dateTime(s.time))]
        : h('span', { class: 'none' }, state || t('side.absent')));
  }

  function direction(r) {
    const a = r.action;
    const idle = a.do === 'nothing' || !r.targets.length;
    if (r.progress === 'done') return ['check', t('direction.done'), 'done'];
    if (r.progress === 'failed') return ['error', r.note || t('direction.failed'), 'failed'];
    if (r.progress === 'skipped') return ['minus', r.note || t('direction.skipped'), 'idle'];
    if (a.do === 'delete_all' && !idle) return ['trash', t('direction.delete'), 'delete'];
    if (idle) return r.status === 'unchanged' ? ['equal', t('direction.in_sync'), 'idle'] : ['minus', t('direction.nothing'), 'idle'];
    if (two()) return a.root === 0 ? ['right', t('direction.to_right'), 'copy'] : ['left', t('direction.to_left'), 'copy'];
    return ['right', t('direction.from_folder', { folder: String(a.root + 1) }), 'copy'];
  }

  function renderRow(n) {
    const r = rowAt(n);
    if (!r) return h('div', { class: 'tr loading' }, h('span', {}, ''), h('span', {}, '\u2026'));
    const s = app.settings();
    const cut = r.path.lastIndexOf('/') + 1;
    const folder = r.path.slice(0, cut).replaceAll('/', '\\');
    const prefix = s.show_root_in_path && rootName(0) ? rootName(0).replace(/[\\/]+$/, '') + '\\' : '';
    const [di, dt, dc] = direction(r);
    const [si, st] = r.question ? ['question', t(`question.${r.question}`)] : [STATUS[r.status], t(`status.${r.status}`)];
    const dir = h('div', { class: 'td center' }, h('button', {
      type: 'button',
      class: `dir ${dc}${r.overridden ? ' overridden' : ''}`,
      tabindex: '-1',
      title: r.overridden ? t('direction.your_choice', { direction: dt }) : dt,
      onclick: (e) => { e.stopPropagation(); pick(n, r.index, {}, true); directionMenu(e.currentTarget); },
    }, !two() && dc === 'copy' && h('b', {}, r.action.root + 1), icon(di), r.question && r.progress === 'pending' && h('span', { class: 'ask' }, '?')));
    const el = h('div', {
      class: `tr${selected.has(r.index) ? ' selected' : ''}${cursor === n ? ' cursor' : ''} ${r.status}`,
      role: 'row',
      'aria-selected': String(selected.has(r.index)),
    },
    h('div', { class: `td center status ${r.question ? 'questionable' : r.status}`, title: st }, icon(si)),
    h('div', { class: 'td name', title: prefix + r.path.replaceAll('/', '\\') + (r.note ? `\n${r.note}` : '') },
      icon(r.folder ? 'folder' : 'file', 'kind'),
      h('span', { class: 'path' },
        !s.collapse_path && (prefix || folder) && h('span', { class: 'dim' }, prefix + folder), r.path.slice(cut)),
      r.dest_newer && h('span', { class: 'tag warn', title: t('table.newer.about') }, t('table.newer')),
      r.note && h('span', { class: 'note' }, r.note)),
    two() ? [renderSide(r, 0), dir, renderSide(r, 1)] : [dir, r.sides.map((_, i) => renderSide(r, i))]);
    el.addEventListener('click', (e) => { scroll.focus(); pick(n, r.index, e); });
    el.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      if (!selected.has(r.index)) pick(n, r.index, {});
      contextMenu({ x: e.clientX, y: e.clientY }, r);
    });
    return el;
  }

  function render() {
    renderHead();
    spacer.style.height = `${total * ROW}px`;
    const [first, last] = visible();
    layer.style.transform = `translateY(${first * ROW}px)`;
    const out = [];
    for (let n = first; n < Math.min(last, total); n++) out.push(renderRow(n));
    layer.replaceChildren(...out);
    empty.hidden = total > 0;
    if (!total) empty.replaceChildren(...[app.emptyText(view)].flat());
    load();
  }

  let frame = 0;
  scroll.addEventListener('scroll', () => {
    head.scrollLeft = scroll.scrollLeft;
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(render);
  });
  new ResizeObserver(() => render()).observe(scroll);

  // ------------------------------------------------------------ selection

  async function pick(n, index, e, keep) {
    if (e.shiftKey && anchor !== null) {
      const all = await allItems();
      const [a, b] = [Math.min(anchor, n), Math.max(anchor, n)];
      if (!e.ctrlKey) selected.clear();
      all.slice(a, b + 1).forEach((i) => selected.add(i));
    } else if (e.ctrlKey) {
      if (!selected.delete(index)) selected.add(index);
      anchor = n;
    } else if (!(keep && selected.has(index))) {
      selected.clear();
      selected.add(index);
      anchor = n;
    }
    cursor = n;
    changed();
  }
  const changed = () => { render(); app.onselect(); };
  const allItems = async () => (await call('view_items', { job: app.job(), view })) || [];

  async function selectAll() {
    (await allItems()).forEach((i) => selected.add(i));
    changed();
  }
  function selectNone() {
    selected.clear();
    changed();
  }
  async function invert() {
    for (const i of await allItems()) if (!selected.delete(i)) selected.add(i);
    changed();
  }

  // ------------------------------------------------------------ choices

  async function choose(action, items = [...selected]) {
    if (!items.length || !app.reviewable()) return;
    const refused = await call('choose', { job: app.job(), items, action });
    if (refused === undefined) return;
    if (refused) {
      toast(action.do === 'copy_from'
        ? t('table.refused.copy', { n: refused, folder: String(action.root + 1), choice: t('direction.delete') })
        : t('table.refused.excluded', { n: refused }));
    }
    app.refresh();
  }

  /** Go back to what the analysis proposed. */
  async function restore() {
    const byAction = new Map();
    const wanted = new Set(selected);
    const views = [...pages.values()].flatMap((p) => p.rows).filter((r) => wanted.delete(r.index));
    // Selected rows may lie outside the loaded pages.
    if (wanted.size) {
      const key = { ...view, collection: 'overridden', find: '' };
      for (let o = 0; ; o += 1000) {
        const p = await call('page', { job: app.job(), view: key, offset: o, limit: 1000 });
        if (!p?.rows.length) break;
        views.push(...p.rows.filter((r) => wanted.delete(r.index)));
      }
    }
    for (const r of views.filter((x) => x.overridden)) {
      const k = JSON.stringify(r.proposed);
      byAction.set(k, [...(byAction.get(k) || []), r.index]);
    }
    for (const [k, items] of byAction) await choose(JSON.parse(k), items);
  }

  /** The only selected row, if it is loaded. */
  const single = () => {
    if (selected.size !== 1) return null;
    const [index] = selected;
    return [...pages.values()].flatMap((p) => p.rows).find((r) => r.index === index) || null;
  };

  const choices = () => {
    const off = !app.reviewable() || !selected.size;
    const only = single();
    return [
      ...app.roots().map((name, i) => ({
        label: two() ? (i ? t('direction.to_left') : t('direction.to_right')) : t('direction.from_place', { folder: String(i + 1), place: shortPlace(name) }),
        title: t('direction.copy.about'),
        icon: two() ? (i ? 'left' : 'right') : 'right',
        key: two() ? (i ? '\u2190' : '\u2192') : '',
        // There is nothing to copy from a folder that lacks the item.
        disabled: off || (only && !only.sides[i]?.present),
        action: () => choose(COPY(i)),
      })),
      { label: t('direction.nothing'), title: t('direction.nothing.about'), icon: 'minus', key: 'Space', disabled: off, action: () => choose(NOTHING) },
      { label: t('direction.delete'), title: t('direction.delete.about'), icon: 'trash', key: 'Del', danger: true, disabled: off, action: () => choose(DELETE) },
      { label: t('direction.restore'), title: t('direction.restore.about'), icon: 'undo', disabled: off, action: restore },
    ];
  };

  const directionMenu = (at) => menu(at, choices());

  function contextMenu(at, r) {
    const never = (what) => async () => {
      const pattern = await call('never_sync', { job: app.job(), item: r.index, what });
      if (pattern) toast(t('table.filter_added', { pattern }));
    };
    const name = r.path.split('/').pop();
    const ext = !r.folder && name.lastIndexOf('.') > 0 ? name.slice(name.lastIndexOf('.')) : '';
    const one = selected.size === 1;
    menu(at, [
      { heading: t('column.direction') }, ...choices(), '-',
      { heading: t('filters.exclude') },
      { label: r.folder ? t('table.never.folder') : t('table.never.file'), title: t('table.never.about'), icon: 'filter', disabled: !one, action: never('item') },
      ext && { label: t('table.never.extension', { pattern: `*${ext}` }), title: t('table.never.about'), disabled: !one, action: never('extension') },
      r.path.includes('/') && { label: t('table.never.parent'), title: t('table.never.about'), disabled: !one, action: never('folder') },
      '-',
      ...app.roots().map((p, i) => ({
        label: t('table.show_in', { folder: String(i + 1), place: shortPlace(p) }),
        icon: 'open',
        disabled: !one || !r.sides[i].present,
        action: () => call('reveal', { job: app.job(), root: i, item: r.index }),
      })),
      '-',
      { label: t('menu.select_all'), key: 'Ctrl+Shift+A', action: selectAll },
      { label: t('menu.invert'), action: invert },
    ]);
  }

  // ------------------------------------------------------------ keyboard

  async function move(to, e) {
    if (!total) return;
    const n = Math.max(0, Math.min(total - 1, to));
    const top = n * ROW;
    if (top < scroll.scrollTop) scroll.scrollTop = top;
    if (top + ROW > scroll.scrollTop + scroll.clientHeight) scroll.scrollTop = top + ROW - scroll.clientHeight;
    const r = rowAt(n) || { index: (await allItems())[n] };
    if (r.index !== undefined) pick(n, r.index, { shiftKey: e.shiftKey });
  }

  scroll.addEventListener('keydown', (e) => {
    const c = cursor ?? -1;
    const jump = Math.max(1, Math.floor(scroll.clientHeight / ROW) - 1);
    const to = { ArrowDown: c + 1, ArrowUp: c - 1, PageDown: c + jump, PageUp: c - jump, Home: 0, End: total - 1 }[e.key];
    if (to !== undefined && !e.ctrlKey) move(to, e);
    else if (e.key === ' ') choose(NOTHING);
    else if (e.key === 'Delete') choose(DELETE);
    else if (two() && e.key === 'ArrowRight') choose(COPY(0));
    else if (two() && e.key === 'ArrowLeft') choose(COPY(1));
    else if (e.key === 'Escape') selectNone();
    else return;
    e.preventDefault();
  });

  function sortBy(sort) {
    // Third click returns to folder order.
    if (view.sort !== sort) Object.assign(view, { sort, descending: false });
    else if (!view.descending) view.descending = true;
    else Object.assign(view, { sort: '', descending: false });
    setView({});
  }

  function setView(change) {
    Object.assign(view, change);
    epoch++;
    pages = new Map();
    loading = new Set();
    total = 0;
    scroll.scrollTop = 0;
    anchor = cursor = null;
    render();
  }

  return { view, setView, reset, refresh, render, selected, choices, selectAll, selectNone, invert, focus: () => scroll.focus() };
}
