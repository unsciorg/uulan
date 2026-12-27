// What a computer's window has around the picture (UI_SPEC.md): the title bar with the displays and
// the toolbar, in fullscreen the floating button and the statistics, as the Mac and Windows viewers.

import { $, el, icon } from './dom.js';
import * as menu from './menu.js';

const ICON = { quality: 'quality', security: 'security', devices: 'devices', tools: 'tools', center: 'center' };
/** The toolbar's names are session_ui's; these two have their menu under another. */
const MENU = { center: 'full' };

export class Bar {
  /** `s`: {pick(id), closed()}. */
  constructor(s) {
    this.s = s;
    this.box = $('bar');
    new ResizeObserver(() => this.fit()).observe(this.box);
  }

  draw(ui) {
    this.ui = ui;
    $('tools').replaceChildren(...ui.toolbar.map((t) => {
      const drawn = t.tool === 'audio' ? (t.active ? 'audio' : 'audio_off') : t.tool === 'fullscreen' && t.active ? 'exit_fullscreen' : ICON[t.tool] ?? t.tool;
      const list = ui.menus[MENU[t.tool] ?? t.tool];
      const b = el('button', { class: t.active ? 'on' : '', title: t.label, 'data-tool': t.tool, ...(list ? { 'aria-haspopup': 'menu' } : { 'aria-pressed': t.active }) }, icon(drawn), el('span', {}, t.label));
      b.onclick = () => (list ? this.open(list, b) : this.s.pick(t.id));
      return b;
    }));
    $('tabs').replaceChildren(...ui.displays.map((d) => el('button', { role: 'tab', class: d.current ? 'on' : '', 'aria-selected': d.current, title: d.tip, onclick: () => this.s.pick(d.id) },
      el('span', { class: 'long' }, d.label), el('span', { class: 'short' }, d.short))));
    this.fit();
  }

  clear(name) {
    this.ui = null;
    $('host').textContent = name;
    this.status('');
    $('tools').replaceChildren();
    $('tabs').replaceChildren();
  }

  status(text) {
    const s = $('status'), had = !!s.textContent;
    if (s.textContent !== text) s.textContent = text;
    if (had !== !!text) this.fit();
  }

  open(list, b) {
    b.classList.add('open');
    menu.open({ list, anchor: b, pick: this.s.pick, onclose: () => {
      b.classList.remove('open');
      this.s.closed();
    } });
  }

  /** The full menu, from its button. */
  center() {
    const b = this.box.querySelector('[data-tool=center]');
    if (b) this.open(this.ui.menus.full, b);
  }

  /** In a narrow window the statistics go first, then the displays' and the tools' names, then the
   * tools but for 全屏 and 控制中心. */
  fit() {
    if (!this.box.offsetParent) return;
    for (let level = 0; level <= 4; level++) {
      this.box.dataset.fit = level;
      if (this.box.scrollWidth <= this.box.clientWidth) return;
    }
  }
}

/** The button a fullscreen picture has at an edge of the screen. All but a lip of it is behind the
 * edge while nobody wants it; dragged, it goes to the nearest edge (core/src/overlay.rs `dock`). */
export class Fab {
  /** `s`: {click(), dropped(side, pos)}. */
  constructor(s) {
    this.s = s;
    const b = (this.b = $('fab'));
    b.append(icon('center'));
    this.side = 'top';
    let from = null, far = false;
    b.addEventListener('pointerenter', () => this.out(true));
    b.addEventListener('pointerleave', () => !from && this.tuck(900));
    b.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      b.setPointerCapture(e.pointerId);
      [from, far] = [e, false];
    });
    b.addEventListener('pointermove', (e) => {
      if (!from) return;
      far ||= Math.hypot(e.clientX - from.clientX, e.clientY - from.clientY) > 6;
      if (!far) return;
      b.classList.add('drag');
      Object.assign(b.style, { left: `${e.clientX - b.offsetWidth / 2}px`, top: `${e.clientY - b.offsetHeight / 2}px` });
    });
    for (const t of ['pointerup', 'pointercancel']) {
      b.addEventListener(t, (e) => {
        if (from && far) {
          const [side, pos] = nearest(e.clientX, e.clientY);
          this.place(side, pos);
          s.dropped(side, pos);
        }
        from = null;
        this.tuck(900);
      });
    }
    // (Not on pointerup: the click would follow, onto what has just opened there.)
    b.addEventListener('click', () => far || s.click());
  }

  place(side, pos) {
    this.side = side;
    this.b.classList.remove('drag');
    this.b.dataset.side = side;
    this.b.style.left = this.b.style.top = '';
    this.b.style.setProperty('--pos', pos);
  }

  /** `show`, and when it has not been there, long enough to be seen. */
  show(on) {
    if (this.b.hidden === !on) return;
    this.b.hidden = !on;
    if (!on) return;
    this.out(true);
    this.tuck(4000);
  }

  out(on) {
    clearTimeout(this.timer);
    this.b.classList.toggle('out', on);
  }

  tuck(ms) {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => (menu.isOpen() ? this.tuck(ms) : this.out(false)), ms);
  }
}

export function nearest(x, y, w = innerWidth, h = innerHeight) {
  const [side] = [['top', y], ['left', x], ['right', w - x], ['bottom', h - y]].reduce((a, b) => (b[1] < a[1] ? b : a));
  const pos = side === 'top' || side === 'bottom' ? x / w : y / h;
  return [side, Math.min(1, Math.max(0, pos))];
}

/** The panel at the bottom right. It only ever gets wider, or it would twitch with the numbers. */
export function drawStats(rows) {
  const box = $('stats');
  box.replaceChildren(...rows.flatMap(([name, value]) => [el('span', {}, name), el('b', {}, value)]));
  const w = Math.ceil(box.getBoundingClientRect().width);
  if (w > (drawStats.w ?? 0)) box.style.minWidth = `${(drawStats.w = w)}px`;
}
