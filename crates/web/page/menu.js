// Menus from the core's entries (core/src/session_ui.rs `entries_json`), with submenus beside them.

import { $, el, icon } from './dom.js';

const root = $('menus');
/** The open menu and its submenus, each beside the one before. */
let stack = [];
let done = null, choose = null, hover = 0;

export const isOpen = () => stack.length > 0;

export function close() {
  if (!isOpen()) return;
  clearTimeout(hover);
  stack = [];
  root.classList.remove('open');
  root.replaceChildren();
  done?.();
  done = null;
}

/** Closes the submenus further in than `depth`. */
function cut(depth) {
  clearTimeout(hover);
  while (stack.length > depth) {
    const m = stack.pop();
    m.of?.setAttribute('aria-expanded', false);
    m.remove();
  }
}

function build(list, depth) {
  const m = el('div', { class: 'menu', role: 'menu', tabIndex: -1 });
  for (const e of list) {
    if (e.separator) {
      m.append(el('hr'));
      continue;
    }
    if (e.header) {
      m.append(el('div', { class: 'head' }, e.label));
      continue;
    }
    // A tick stands where the icon is, as in Windows' menus.
    const mark = el('span', { class: 'mark' }, e.checked ? icon('check') : e.icon ? icon(e.icon) : null);
    const name = el('span', { class: 'name' }, e.label);
    if (e.items) {
      const b = el('button', { role: 'menuitem', 'aria-haspopup': 'menu', 'aria-expanded': false }, mark, name, icon('forward'));
      b.enter = () => stack[depth]?.of === b || beside(b, e.items, depth);
      b.onclick = b.enter;
      b.onpointerenter = (p) => p.pointerType === 'mouse' && later(b.enter);
      m.append(b);
      continue;
    }
    const b = el('button', { role: e.checked ? 'menuitemcheckbox' : 'menuitem', ...(e.checked && { 'aria-checked': true }), class: e.icon === 'disconnect' ? 'bad' : e.id == null ? 'info' : '', disabled: e.id == null || e.enabled === false },
      mark, name, e.keys ? el('span', { class: 'keys' }, e.keys) : null);
    b.onclick = () => {
      const run = choose;
      close();
      run(e.id);
    };
    b.onpointerenter = (p) => p.pointerType === 'mouse' && later(() => cut(depth));
    m.append(b);
  }
  return m;
}

/** After a moment on it: on the way to a submenu the pointer crosses other entries. */
function later(run) {
  clearTimeout(hover);
  hover = setTimeout(run, 110);
}

const GAP = 8;
const within = (v, size, all) => Math.max(GAP, Math.min(v, all - size - GAP));

function beside(b, list, depth) {
  cut(depth);
  const m = build(list, depth + 1);
  m.of = b;
  b.setAttribute('aria-expanded', true);
  root.append(m);
  stack.push(m);
  m.style.maxHeight = `${innerHeight - 2 * GAP}px`;
  const p = b.parentElement.getBoundingClientRect(), a = b.getBoundingClientRect(), w = m.offsetWidth;
  const left = p.right + w - 4 > innerWidth - GAP && p.left - w + 4 >= GAP ? p.left - w + 4 : p.right - 4;
  m.style.left = `${within(left, w, innerWidth)}px`;
  m.style.top = `${within(a.top - 6, m.offsetHeight, innerHeight)}px`;
}

/**
 * `anchor`: the button it belongs to, and `side` the edge of the screen that is at, which the menu
 * opens away from (the top one if there is none). `night`: dark whatever the theme, as over a
 * picture. `pick(id)` once it is closed; `onclose`.
 */
export function open({ list, anchor, side = 'top', night, pick, onclose }) {
  close();
  root.classList.toggle('night', !!night);
  root.classList.add('open');
  [choose, done] = [pick, onclose];
  const m = build(list, 1);
  stack = [m];
  root.append(m);
  const a = anchor.getBoundingClientRect(), gap = 6, W = innerWidth, H = innerHeight;
  const sideways = side === 'left' || side === 'right';
  m.style.maxHeight = `${sideways ? H - 2 * GAP : (side === 'top' ? H - a.bottom : a.top) - gap - GAP}px`;
  const w = m.offsetWidth, h = m.offsetHeight;
  const x = { left: a.right + gap, right: a.left - gap - w }[side] ?? (a.left + w > W - GAP ? a.right - w : a.left);
  const y = { top: a.bottom + gap, bottom: a.top - gap - h }[side] ?? a.top;
  m.style.left = `${within(x, w, W)}px`;
  m.style.top = `${within(y, h, H)}px`;
  m.focus({ preventScroll: true });
}

root.addEventListener('keydown', (e) => {
  const m = stack.findLast((s) => s.contains(document.activeElement)) ?? stack[0];
  if (!m) return;
  const all = [...m.querySelectorAll('button:not(:disabled)')], at = all.indexOf(document.activeElement);
  const to = { ArrowDown: at + 1, ArrowUp: at < 0 ? -1 : at - 1, Home: 0, End: -1 }[e.key];
  if (e.key === 'Escape' || e.key === 'Tab') close();
  else if (e.key === 'ArrowRight') {
    if (!all[at]?.enter) return;
    all[at].enter();
    stack.at(-1).querySelector('button:not(:disabled)')?.focus();
  } else if (e.key === 'ArrowLeft') {
    if (!m.of) return;
    m.of.focus();
    cut(stack.indexOf(m));
  } else if (to !== undefined) {
    all.at(to % all.length)?.focus();
  } else return;
  e.preventDefault();
});
root.addEventListener('pointerdown', (e) => {
  if (e.target !== root) return;
  e.preventDefault();
  close();
});
root.addEventListener('contextmenu', (e) => e.preventDefault());
