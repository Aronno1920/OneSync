// The window for activating OneSync Pro. It needs no connection to the internet.

import { button, call, dialog, h, icon, invoke, toast } from './util.js';
import { t } from './i18n.js';

/** Resolves with true if OneSync Pro has just been activated. */
export async function showActivation(company) {
  const a = await call('activation');
  if (!a) return false;
  let done = false;

  const key = h('input', {
    type: 'text', autofocus: true, spellcheck: 'false', autocomplete: 'off', 'aria-label': t('activation.key'),
    oninput: () => { check.disabled = !key.value.trim(); problem.hidden = true; },
    onkeydown: (e) => { if (e.key === 'Enter' && !check.disabled) test(); },
  });
  const problem = h('p', { class: 'problem', role: 'alert', hidden: true });
  const test = async () => {
    check.disabled = true;
    try {
      await invoke('activate', { key: key.value });
      done = true;
      key.closest('dialog').close();
    } catch (e) {
      problem.textContent = String(e);
      problem.hidden = false;
      check.disabled = false;
      key.focus();
      key.select();
    }
  };
  const check = button(t('activation.check'), test, { disabled: true, cls: 'primary' });

  const over = !a.days_left;
  const enter = () => [
    h('p', { class: over ? 'free over' : 'free' }, over ? t('activation.over', { days: a.days }) : t('activation.free', { days: a.days, n: a.days_left })),
    h('div', { class: 'activation-key' }, h('span', {}, t('activation.key')), key, check),
    problem,
    h('p', {}, t('activation.contact', { company })),
  ];
  const id = h('input', { type: 'text', readonly: true, value: a.hardware_id, 'aria-label': t('activation.hardware_id'), onfocus: () => id.select() });
  await dialog(t('activation.title'), [
    h('h1', {}, t('activation.heading')),
    a.active ? h('p', { class: 'activated' }, icon('check'), t('activation.active')) : enter(),
    h('label', { class: 'activation-id' }, h('span', {}, t('activation.hardware_id')), id),
  ], [[a.active ? t('button.close') : t('button.cancel'), null]], { cls: 'activation' });
  if (done) toast(t('activation.active'));
  return done;
}
