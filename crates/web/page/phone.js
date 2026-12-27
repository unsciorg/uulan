// What a phone needs besides the picture: a keyboard with the keys its own lacks, and a mouse's
// buttons and wheel (as the apps' KeyboardDock and MouseButtonsOverlay).

import { $, el, icon } from './dom.js';

const SPECIAL = { Backspace: 'Backspace', Enter: 'Enter', Tab: 'Tab', Delete: 'Delete', Escape: 'Escape' };
for (const k of ['Left', 'Right', 'Up', 'Down']) SPECIAL[`Arrow${k}`] = `Arrow${k}`;

/** As the host calls them, and their scancodes there: these go past the key mapping. */
const MODIFIERS = {
  mac: [['⌘', 0xe05b], ['⌥', 0x38], ['⌃', 0x1d], ['⇧', 0x2a]],
  windows: [['Ctrl', 0x1d], ['Alt', 0x38], ['Shift', 0x2a], ['Win', 0xe05b]],
};
const STRIP = [['Esc', 'Escape'], ['Tab', 'Tab'], ['↑', 'ArrowUp'], ['↓', 'ArrowDown'], ['←', 'ArrowLeft'], ['→', 'ArrowRight'], ['Del', 'Delete']];
const MORE = [['Enter', 'Enter'], ['⌫', 'Backspace'], ['Home', 'Home'], ['End', 'End'], ['PgUp', 'PageUp'], ['PgDn', 'PageDown'], ...Array.from({ length: 12 }, (_, i) => [`F${i + 1}`, `F${i + 1}`])];

/** The keyboard: a bar with two tabs, 输入法 (the phone's own) and 快捷键, on top of whichever is
 * open. A modifier stays down until the next key. */
export class SoftKeyboard {
  /** `s`: {core, codes, ask(v), os(), combos(): [{id, label, keys}], pick(id), arrange()}. */
  constructor(s) {
    this.s = s;
    this.box = $('dock');
    this.field = $('typing');
    this.on = false;
    this.tab = 'ime';
    /** What the phone's keyboard and this take of the window at the bottom. */
    this.height = 0;
    this.mods = new Set(); // scancodes held for the next key
    const f = this.field;
    // Some text in it, or its keyboard says nothing of the delete key.
    const refill = () => {
      f.value = '\u200b\u200b';
      f.setSelectionRange(2, 2);
    };
    const type = (text) => {
      if (!text) return;
      s.ask({ do: 'text', text });
      this.lift();
    };
    let composing = false;
    f.addEventListener('compositionstart', () => (composing = true));
    f.addEventListener('compositionend', (e) => {
      composing = false;
      type(e.data);
      refill();
    });
    f.addEventListener('beforeinput', (e) => {
      if (composing || e.inputType === 'insertCompositionText') return;
      const key = { deleteContentBackward: 'Backspace', deleteWordBackward: 'Backspace', deleteContentForward: 'Delete', insertLineBreak: 'Enter', insertParagraph: 'Enter' }[e.inputType];
      if (key) this.press(key);
      else type(e.data ?? e.dataTransfer?.getData('text/plain'));
      e.preventDefault();
    });
    f.addEventListener('input', () => !composing && refill());
    f.addEventListener('keydown', (e) => {
      // The rest comes as input.
      if (!e.isComposing && SPECIAL[e.key] && e.key !== 'Backspace' && e.key !== 'Enter') {
        e.preventDefault();
        this.press(SPECIAL[e.key]);
      }
      e.stopPropagation();
    });
    f.addEventListener('focus', refill);
    // (Its own button puts the phone's keyboard away.)
    f.addEventListener('blur', () => setTimeout(() => this.on && this.tab === 'ime' && document.activeElement !== f && this.show(false), 200));
    visualViewport?.addEventListener('resize', () => this.place());
    visualViewport?.addEventListener('scroll', () => this.place());
    navigator.virtualKeyboard?.addEventListener('geometrychange', () => this.place());
  }

  press(code) {
    const sc = this.s.codes[code];
    this.s.core('key', sc, 1);
    this.s.core('key', sc, 0);
    this.lift();
  }

  hold(sc, on) {
    this.s.ask({ do: 'hold', key: sc, on });
    if (on) this.mods.add(sc);
    else this.mods.delete(sc);
    this.mark();
  }

  /** ⌘ and the like go up again after the key they were for. */
  lift() {
    for (const sc of [...this.mods]) this.hold(sc, false);
  }

  mark() {
    this.box.querySelectorAll('[data-mod]').forEach((b) => b.setAttribute('aria-pressed', this.mods.has(Number(b.dataset.mod))));
  }

  show(on, tab = 'ime') {
    this.on = on;
    this.tab = tab;
    if (on) {
      this.build();
      this.box.hidden = false;
      // (Chrome then says how much its keyboard covers.)
      if (navigator.virtualKeyboard) navigator.virtualKeyboard.overlaysContent = true;
      if (tab === 'ime') this.field.focus({ preventScroll: true });
      else this.field.blur();
    } else {
      this.lift();
      this.box.hidden = true;
      this.field.blur();
    }
    this.place();
  }

  place() {
    if (!this.on) {
      this.height = 0;
      return this.s.arrange();
    }
    const vv = visualViewport, seen = vv ? innerHeight - vv.height - vv.offsetTop : 0;
    const ime = this.tab === 'ime', below = ime ? Math.max(0, seen, navigator.virtualKeyboard?.boundingRect.height ?? 0) : 0;
    // In fullscreen some browsers don't say that there is a keyboard, which would hide the keys:
    // they go to the top then, and the picture out of the way of a keyboard as they usually are.
    const unknown = ime && below < 1 && !!document.fullscreenElement;
    this.box.classList.toggle('top', unknown);
    this.box.classList.toggle('over', below > 0);
    this.box.style.bottom = unknown ? '' : `${below}px`;
    this.height = unknown ? innerHeight * (innerHeight > innerWidth ? 0.42 : 0.6) : below + this.box.offsetHeight;
    this.s.arrange();
  }

  build() {
    // The field keeps the focus, or the phone's keyboard goes away.
    const keep = (e) => e.preventDefault();
    const key = ([label, code]) => el('button', { class: 'key', onpointerdown: keep, onclick: () => this.press(code) }, label);
    const tab = (label, id) => el('button', { class: 'tab', role: 'tab', 'aria-selected': this.tab === id, onpointerdown: keep, onclick: () => this.tab !== id && this.show(true, id) }, label);
    const mods = MODIFIERS[this.s.os()].map(([label, sc]) => el('button', { class: 'key', 'data-mod': sc, 'aria-pressed': false, onpointerdown: keep, onclick: () => this.hold(sc, !this.mods.has(sc)) }, label));
    const parts = [
      el('div', { class: 'tabs', role: 'tablist' }, tab('输入法', 'ime'), tab('快捷键', 'keys')),
      el('div', { class: 'strip' }, ...mods, el('i'), ...STRIP.map(key)),
      el('button', { class: 'shut', 'aria-label': '收起键盘', onpointerdown: keep, onclick: () => this.show(false) }, icon('hide_keyboard')),
    ];
    if (this.tab === 'keys') {
      parts.push(el('div', { class: 'keys' },
        el('div', { class: 'combos' }, ...this.s.combos().map((c) => el('button', { onclick: () => {
          this.s.pick(c.id);
          this.lift();
        } }, c.label, el('small', {}, c.keys)))),
        el('div', { class: 'grid' }, ...MORE.map(key))));
    }
    this.box.replaceChildren(...parts);
    this.mark();
  }
}

/** One finger on `e`, wherever it goes: `down()`, `move(dx, dy, dt, far)`, `up()`. */
function follow(e, { down, move, up }) {
  let id = null, from, last;
  e.addEventListener('pointerdown', (p) => {
    p.preventDefault();
    if (id !== null) return;
    id = p.pointerId;
    from = last = p;
    e.setPointerCapture(id);
    down();
  });
  e.addEventListener('pointermove', (p) => {
    if (p.pointerId !== id) return;
    move(p.clientX - last.clientX, p.clientY - last.clientY, p.timeStamp - last.timeStamp, [p.clientX - from.clientX, p.clientY - from.clientY]);
    last = p;
  });
  for (const t of ['pointerup', 'pointercancel']) {
    e.addEventListener(t, (p) => {
      if (p.pointerId !== id) return;
      id = null;
      up();
    });
  }
  e.addEventListener('contextmenu', (p) => p.preventDefault());
}

const SIZE = 50, WHEEL = { w: 28, h: 112, knob: 40 };

/** Left and right in the middle below, the middle button and a wheel at the right: held with one
 * thumb while another finger moves the pointer, they drag. A finger that slides off the button it
 * holds moves the pointer too, so one hand can drag as well. */
export class MouseButtons {
  /** `s`: {button(b, down), nudge(dx, dy, dt), scroll(dy), buzz()}. */
  constructor(s) {
    this.box = $('mouse');
    this.parts = [['鼠标左键', 0, 'left'], ['鼠标右键', 1, 'right'], ['鼠标中键', 2, 'middle']].map(([label, b, part]) => {
      const e = el('div', { class: `button ${part}`, role: 'button', 'aria-label': label }, el('i'));
      let sliding = false;
      follow(e, {
        down: () => {
          sliding = false;
          e.classList.add('on');
          s.buzz();
          s.button(b, true);
        },
        // A thumb that only presses never sits quite still.
        move: (dx, dy, dt, far) => (sliding ||= Math.hypot(...far) >= 10) && s.nudge(dx, dy, dt),
        up: () => {
          e.classList.remove('on');
          s.button(b, false);
        },
      });
      return e;
    });
    const knob = el('b', {}, icon('up'), el('i'), icon('up')), travel = (WHEEL.h - WHEEL.knob) / 2 - 3;
    this.wheel = el('div', { class: 'wheel', role: 'img', 'aria-label': '鼠标滚轮' }, knob);
    // Held away from its middle it scrolls, the further the faster (the Android app's WheelPull.kt).
    let pull = 0, rest = 0, last = 0, held = false;
    const turn = (t) => {
      if (!held) return;
      const dt = last ? Math.min((t - last) / 1000, 0.1) : 0, far = Math.abs(pull);
      last = t;
      if (far > 0.12) {
        rest += (pull < 0 ? 1 : -1) * (2 + 26 * far * far) * 120 * dt;
        const n = Math.trunc(rest);
        rest -= n;
        if (n) s.scroll(n);
      }
      requestAnimationFrame(turn);
    };
    const show = (v) => {
      pull = v;
      knob.style.transform = `translateY(${v * travel}px)`;
    };
    follow(this.wheel, {
      down: () => {
        [held, last, rest] = [true, 0, 0];
        this.wheel.classList.add('on');
        requestAnimationFrame(turn);
      },
      move: (_dx, _dy, _dt, [, y]) => show(Math.max(-1, Math.min(1, y / travel))),
      up: () => {
        held = false;
        this.wheel.classList.remove('on');
        show(0);
      },
    });
    this.box.append(...this.parts, this.wheel);
  }

  /** In a window of `w`×`h` with `right` and `bottom` of it taken. */
  place(w, h, right, bottom) {
    const open = { w: w - right, h: h - bottom }, wide = w > h, half = SIZE / 2 + 11;
    const row = Math.min(h * (wide ? 0.73 : 0.72), open.h - SIZE / 2 - 14);
    const side = wide ? Math.min(h / 2, open.h / 2) : Math.min(row, open.h - WHEEL.h / 2 - 14);
    const wheel = open.w - WHEEL.w / 2 - 12, middle = wheel - WHEEL.w / 2 - 12 - SIZE / 2;
    // Upright there is no room beside the picture's middle: all in one row, the thumbs' way round.
    const pair = wide ? w / 2 : Math.min(w * 0.3, middle - SIZE * 2 - 11);
    const at = (e, x, y) => Object.assign(e.style, { left: `${x}px`, top: `${y}px` });
    const [l, r, m] = this.parts;
    at(l, pair - half, row);
    at(r, pair + half, row);
    at(m, middle, side);
    at(this.wheel, wheel, side);
  }
}
