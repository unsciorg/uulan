// Rows of settings on cards: on the settings page and, over the picture, in a phone's panel
// (panel.js), which look the same but for their colours.

import { el, icon } from './dom.js';

export const card = (...rows) => el('div', { class: 'card' }, ...rows);
export const heading = (text, hint) => el('h3', {}, text, hint ? el('small', {}, hint) : null);
export const note = (text) => el('p', { class: 'hint' }, text);
const words = (title, small) => el('span', { class: 'words' }, title, small ? el('small', {}, small) : null);

export function toggle(title, on, set, { note: small, off } = {}) {
  const b = el('button', { type: 'button', class: 'line', role: 'switch', 'aria-checked': !!on, disabled: !!off }, words(title, small), el('i', { class: 'switch' }));
  b.onclick = () => {
    const now = b.getAttribute('aria-checked') !== 'true';
    b.setAttribute('aria-checked', now);
    set(now);
  };
  return b;
}

/** Goes on to a page, or with `once` just does something. */
export const go = (title, run, { value, note: small, once, tint = '', off } = {}) =>
  el('button', { type: 'button', class: `line ${tint}`, disabled: !!off, onclick: run }, words(title, small), value ? el('span', { class: 'value' }, value) : null, once ? null : icon('forward'));

/** One of several, below each other. */
export const choice = (title, chosen, run, { detail, off } = {}) =>
  el('button', { type: 'button', class: 'line choice', role: 'radio', 'aria-checked': !!chosen, disabled: !!off, onclick: () => chosen || run() }, el('i', { class: 'dot' }), words(title, detail));

/** One of a few, in a row. `list`: [{id, title, detail}]. */
export function segments(list, chosen, set, { label } = {}) {
  const box = el('div', { class: 'segments', role: 'radiogroup', ...(label && { 'aria-label': label }) });
  box.append(...list.map((o) => el('button', { type: 'button', role: 'radio', 'aria-checked': o.id === chosen, disabled: !!o.off, onclick: (e) => {
    if (e.currentTarget.getAttribute('aria-checked') === 'true') return;
    for (const b of box.children) b.setAttribute('aria-checked', b === e.currentTarget);
    set(o.id);
  } }, o.title, o.detail ? el('small', {}, o.detail) : null)));
  return box;
}

/** Tells its value while it is moved, and sets it when it is let go. */
export function slider(title, { value, min, max, step, say, set }) {
  const shown = el('output', {}, say(value));
  const range = el('input', { type: 'range', 'aria-label': title });
  // (In this order: a value is cut to the range there is.)
  Object.assign(range, { min, max, step, value });
  const fill = () => range.style.setProperty('--at', `${((range.value - min) / (max - min)) * 100}%`);
  range.oninput = () => {
    shown.textContent = say(Number(range.value));
    fill();
  };
  range.onchange = () => set(Number(range.value));
  fill();
  return el('label', { class: 'line slide' }, words(title), shown, range);
}

/** `list`: [[id, label, off]]. */
export const select = (title, list, chosen, set, { note: small } = {}) =>
  el('label', { class: 'line' }, words(title, small), el('select', { onchange: (e) => set(list[e.target.selectedIndex][0]) }, ...list.map(([id, label, off]) => el('option', { selected: id === chosen, disabled: !!off }, label))));

/** Something else in a row of its own. */
export const line = (title, small, ...controls) => el('div', { class: 'line' }, words(title, small), ...controls);
