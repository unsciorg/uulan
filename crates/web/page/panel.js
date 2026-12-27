// What a phone or tablet has around the picture (UI_SPEC.md, 手机端): the toolbar at the right edge,
// or along the bottom of a phone held upright, and the panel it opens. The panel has what the menu
// has (`ui.items`, web-viewer/src/session.rs `by_name`), laid out for a thumb.

import { card, choice, go, heading, note, segments, slider, toggle } from './controls.js';
import { $, el, icon } from './dom.js';

export const TOUCH_MODES = [
  { id: 'direct', title: '屏幕触控', note: '点哪里就是哪里：轻点左键，长按右键，按住拖动，双指滑动滚动' },
  { id: 'trackpad', title: '鼠标指针', note: '屏幕当触控板：单指移动指针，轻点左键，双指轻点右键，长按后拖动，双指滑动滚动' },
];
export const HIDING = [['never', '始终显示'], ['game', '游戏模式时隐藏'], ['always', '一直收起']];
export const speed = (s) => slider('指针速度', { value: s.prefs.sensitivity, min: 0.25, max: 2.5, step: 0.05, say: (v) => `${v.toFixed(2)}×`, set: (v) => s.pref('sensitivity', v) });

const TITLES = { display: '显示', screen: '超级屏', codec: '编码', resolution: '传输分辨率上限', security: '安全', input: '鼠标与键盘', keys: '按键映射', more: '更多', files: '文件传输', network: '网络状态', hiding: '自动隐藏工具栏' };
/** Why an entry can't be used, which the menu says at its end in brackets. */
const why = (e) => (e?.enabled === false ? /（([^（）]*)）$/.exec(e.label)?.[1] : null);

export class Panel {
  /**
   * `s`: {ui(), settings(), stats(), host(), decoder(), qualities(): their names, prefs,
   * pref(key, value), pick(id), ask(v), arrange(), layout, whole(), fill(), watching(), watch(on),
   * paste(), release(), buzzes, full(): whether it is; fullscreen, turn: functions, where the
   * browser can}.
   */
  constructor(s) {
    this.s = s;
    this.box = $('panel');
    this.on = false;
    this.path = [];
    // It is dragged and scrolled, and none of it goes to the host.
    this.box.addEventListener('contextmenu', (e) => e.preventDefault());
  }

  open(...path) {
    this.on = true;
    this.path = path;
    this.box.hidden = false;
    this.draw();
    this.s.arrange();
  }

  shut() {
    if (!this.on) return;
    this.on = false;
    this.box.hidden = true;
    this.s.arrange();
  }

  /** A page up, or away. */
  back() {
    if (!this.path.length) return this.shut();
    this.path.pop();
    this.draw('back');
  }

  go(page) {
    this.path.push(page);
    this.draw('on');
  }

  /** `way`: how one got to the page; none: the same page, something in it has changed. */
  draw(way) {
    const ui = this.s.ui();
    // (Not under a finger that is on a slider.)
    if (!this.on || !ui || (!way && this.box.querySelector('input:active'))) return;
    const page = this.path.at(-1), old = this.box.querySelector('.page'), at = way ? 0 : old?.scrollTop ?? 0;
    const tiles = way ? 0 : this.box.querySelector('.tiles')?.scrollLeft ?? 0;
    const head = page
      ? el('header', {}, el('button', { 'aria-label': '返回', onclick: () => this.back() }, icon('back')), el('h2', {}, TITLES[page]))
      : this.shield(ui);
    const body = el('div', { class: `page ${way ?? ''}` }, ...this[page ?? 'root'](ui, ui.items).flat().filter(Boolean));
    this.box.replaceChildren(head, body);
    body.scrollTop = at;
    const row = body.querySelector('.tiles');
    if (row) row.scrollLeft = tiles;
  }

  /** New statistics. */
  tick() {
    if (!this.on || this.path.at(-1) !== 'network') return;
    const shown = this.box.querySelectorAll('.fact b'), facts = this.facts();
    if (shown.length !== facts.length) return this.draw();
    facts.forEach(([, value], i) => (shown[i].textContent = value));
  }

  facts() {
    return [['对方', this.s.host()], ...(this.s.stats()?.rows ?? []), ['解码', this.s.decoder()]];
  }

  // ---- pages ----

  /** Whether whoever is at the other computer can see what is done there. */
  shield(ui) {
    const [name, text, cls] = {
      cover: ['security', '隐私屏已开启，对方屏幕看不到操作', 'good'],
      dark: ['security', '对方屏幕已熄灭', 'good'],
      off: ['seen', '对方屏幕能看到你的操作', 'warn'],
    }[ui.privacy];
    return el('button', { class: `shield ${cls}`, onclick: () => this.go('security') }, icon(name), text, icon('forward'));
  }

  root(ui, items) {
    const { s } = this;
    const tile = (drawn, label, run, { on, cls = '' } = {}) =>
      el('button', { class: `tile ${cls}`, ...(on !== undefined && { 'aria-pressed': !!on }), onclick: run }, icon(drawn), label);
    const away = (run) => () => {
      this.shut();
      run();
    };
    const mode = TOUCH_MODES.find((m) => m.id === s.prefs.mode);
    return [
      el('div', { class: 'tiles' }, ...[
        tile('disconnect', '退出远控', away(() => s.pick(items.Disconnect.id)), { cls: 'bad' }),
        s.fullscreen && tile(s.full() ? 'exit_fullscreen' : 'fullscreen', s.full() ? '退出全屏' : '全屏', away(s.fullscreen)),
        s.turn && tile('rotate', '旋转屏幕', away(s.turn)),
        tile(items.Audio.checked ? 'audio' : 'audio_off', '声音', () => s.pick(items.Audio.id), { on: items.Audio.checked }),
        tile('eye', '仅观看', () => {
          s.watch(!s.watching());
          this.draw();
        }, { on: s.watching() }),
        s.layout.zoomed ? tile('whole', '完整显示', s.whole) : tile('fill', '铺满屏幕', s.fill),
        tile('paste', '粘贴', away(s.paste)),
        tile('refresh', '刷新画面', () => s.pick(items.Refresh.id)),
      ].filter(Boolean)),
      heading('操作'),
      card(toggle('游戏模式', ui.game, away(() => s.pick(items.Game.id)), { note: '指针锁在对方画面里，适合转视角的游戏' })),
      card(
        el('div', { class: 'pad' }, segments(TOUCH_MODES, s.prefs.mode, (v) => {
          s.pref('mode', v);
          this.draw();
        }), note(mode.note)),
        s.prefs.mode === 'trackpad' && toggle('显示鼠标按键', s.prefs.buttons, (on) => s.pref('buttons', on)),
      ),
      card(...['display', 'security', 'input', 'more'].map((p) => go(TITLES[p], () => this.go(p)))),
    ];
  }

  display(ui, items) {
    const { s } = this, own = items.Quality.at(-1), custom = own.checked, set = s.settings();
    const picked = (list) => list.find((e) => e.checked)?.id;
    const at = items.Quality.findIndex((e) => e.checked);
    const parts = [
      heading('帧率与画质'),
      card(
        el('div', { class: 'pad' },
          segments(items.Fps.toReversed().map((e) => ({ id: e.id, title: e.label.replace(' ', '') })), picked(items.Fps), s.pick, { label: '帧率' }),
          segments([{ id: false, title: '预设画质' }, { id: true, title: '自定义码率' }], custom, (on) => (on ? s.ask({ do: 'mbps', mbps: set.custom_mbps }) : s.pick(items.Quality[2].id))),
          !custom && segments(items.Quality.slice(0, -1).map((e, i) => ({ id: e.id, title: s.qualities()[i], detail: `${ui.mbps[i]}M` })), picked(items.Quality), s.pick, { label: '画质' })),
        custom && slider('码率上限', { value: set.custom_mbps, min: 2, max: 400, step: 2, say: (v) => `${v} Mbit/s`, set: (v) => s.ask({ do: 'mbps', mbps: v }) }),
        el('div', { class: 'pad' }, note(`画面一直在动时最多约 ${Math.round((ui.mbps[at] * 60) / 8)} MB/分钟，不动时少得多`))),
    ];
    if (ui.displays.length || items.SuperScreen) {
      parts.push(heading('多显示屏管理'), card(
        ...ui.displays.map((d) => choice(d.label, d.current, () => s.pick(d.id), { detail: d.tip })),
        items.SuperScreen && go(TITLES.screen, () => this.go('screen'), { value: items.SuperScreen.some((e) => e.checked) ? '已开启' : '关闭' })));
    }
    const chosen = (list) => list.find((e) => e.checked)?.label.replace(/（.*/, '');
    const flag = (e, title, small) => toggle(title, e.checked, () => s.pick(e.id), { note: why(e) ?? small, off: e.enabled === false });
    parts.push(heading('画面'), card(
      go(TITLES.resolution, () => this.go('resolution'), { value: chosen(items.Resolution) }),
      go(TITLES.codec, () => this.go('codec'), { value: chosen(items.Codec) }),
      flag(items.Chroma444, '4:4:4 清晰文字', '小字和彩色文字更清楚，码率更高'),
      flag(items.Regions, '局部更新', '只传屏幕上变化的部分'),
      flag(items.CursorInVideo, '光标画进视频')),
    note('画面按这块屏幕的大小传，放大后自动换成更清楚的一档，不用手动调分辨率。'));
    return parts;
  }

  screen(ui, items) {
    return [
      note('对方的窗口集中到一块选定大小的虚拟显示器上，实体显示器不出画面。再点一次恢复。'),
      // (The one that is on is picked again to end it.)
      card(...items.SuperScreen.map((e) => choice(e.label, false, () => this.s.pick(e.id))).map((b, i) => {
        b.setAttribute('aria-checked', items.SuperScreen[i].checked);
        return b;
      })),
    ];
  }

  choices(list) {
    return card(...list.map((e) => choice(e.label, e.checked, () => this.s.pick(e.id), { off: e.enabled === false })));
  }

  codec(ui, items) {
    return [this.choices(items.Codec)];
  }

  resolution(ui, items) {
    return [this.choices(items.Resolution), note('一般不用限制。对方显卡编码太慢、帧率上不去时再选低一档。')];
  }

  security(ui, items) {
    const { s } = this, { Privacy: cover, DisplayOff: dark, PickPrivacyImage: image, ClearPrivacyImage: black } = items;
    if (!cover && !dark) return [note('对方的系统不支持隐私屏。')];
    return [
      card(
        cover && toggle('隐私屏', cover.checked, () => s.pick(cover.id), { note: '对方屏幕盖黑，这边照常看到桌面' }),
        dark && toggle('熄屏', dark.checked, () => s.pick(dark.id), { note: '对方的显示器不出画面，断开后自动恢复' })),
      image && card(
        go('隐私屏图片', () => s.pick(image.id), { value: black.enabled ? '更换' : '选择图片', once: true }),
        black.enabled && go('恢复黑屏', () => s.pick(black.id), { once: true, tint: 'warn' })),
    ];
  }

  input(ui, items) {
    const { s } = this;
    return [
      heading('鼠标'),
      card(speed(s), toggle('自然滚动', s.prefs.natural, (on) => s.pref('natural', on), { note: '双指滑动时，画面跟着手指走' }),
        s.buzzes && toggle('震动反馈', s.prefs.buzz, (on) => s.pref('buzz', on))),
      heading('键盘'),
      card(items.MapKey && go(TITLES.keys, () => this.go('keys'), { note: '接了实体键盘时用' }), go('释放所有按键', s.release, { once: true })),
    ];
  }

  keys(ui) {
    // The menu has a submenu per key, called what it is now.
    const subs = ui.menus.devices.filter((e) => e.items && /→/.test(e.label));
    return [
      ...subs.flatMap((e) => [heading(e.label), this.choices(e.items)]),
      card(go('还原默认按键', () => this.s.pick(ui.items.ResetKeys.id), { once: true, off: !ui.items.ResetKeys.enabled })),
    ];
  }

  more(ui, items) {
    const { s } = this;
    return [
      card(
        go(TITLES.files, () => this.go('files')),
        go(TITLES.network, () => this.go('network'), { value: s.stats()?.rows.find(([k]) => k === '网络')?.[1] }),
        go(TITLES.hiding, () => this.go('hiding'), { value: HIDING.find(([id]) => id === s.prefs.hide)[1] })),
      card(toggle('剪贴板同步', items.Clipboard.checked, () => s.pick(items.Clipboard.id)), go('粘贴本机文字', () => {
        this.shut();
        s.paste();
      }, { once: true })),
      card(toggle('保持屏幕常亮', s.prefs.awake, (on) => s.pref('awake', on))),
    ];
  }

  files(ui, items) {
    const { s } = this;
    const row = (e, title, tint) => e && e.enabled !== false && go(title, () => {
      this.shut();
      s.pick(e.id);
    }, { once: true, tint });
    return [
      card(row(items.SendFiles, '发送文件…'), row(items.BrowseFiles, '从对方下载…'), row(items.PullFiles, '接收对方复制的文件')),
      items.CancelFiles.enabled && card(row(items.CancelFiles, '取消所有传输', 'bad')),
    ];
  }

  network(ui, items) {
    const fact = (name, value) => el('div', { class: 'fact' }, name, el('b', {}, value));
    return [card(...this.facts().map((r) => fact(...r))), card(toggle('在画面旁显示统计', items.Stats.checked, () => this.s.pick(items.Stats.id)))];
  }

  hiding() {
    const { s } = this;
    return [
      card(...HIDING.map(([id, title]) => choice(title, s.prefs.hide === id, () => {
        s.pref('hide', id);
        this.draw();
      }))),
      note('收起后屏幕边上留一个小标签，点它工具栏就回来，几秒不用再自己收起。'),
    ];
  }
}

const SWIPE = 48;

/** The four things done most, always at hand. A swipe along it goes to the next display. */
export class Rail {
  /** `s`: {panel(), keyboard(), desktop(), windows(), display(step), hides(), arrange(), buzz()}. */
  constructor(s) {
    this.s = s;
    this.box = $('rail');
    this.tab = $('rail-tab');
    this.out = false;
    let from = null, swiped = false;
    const button = (name, drawn, label, run) => {
      const b = el('button', { 'data-do': name, onclick: () => {
        if (swiped) return;
        s.buzz();
        this.used();
        run();
      } }, icon(drawn), el('span', {}, label));
      return b;
    };
    this.dots = el('div', { class: 'dots' });
    this.box.append(
      button('panel', 'center', '操作', s.panel), button('keyboard', 'devices', '键盘', s.keyboard),
      button('desktop', 'desktop', '显示桌面', s.desktop), button('windows', 'windows', '展示所有窗口', s.windows), this.dots);
    const along = (e) => (this.box.offsetWidth > this.box.offsetHeight ? e.clientX : e.clientY);
    this.box.addEventListener('pointerdown', (e) => ([from, swiped] = [along(e), false]));
    this.box.addEventListener('pointermove', (e) => {
      if (from === null || swiped || Math.abs(along(e) - from) < SWIPE || !this.dots.children.length) return;
      swiped = true;
      this.used();
      s.display(along(e) < from ? 1 : -1);
    });
    for (const t of ['pointerup', 'pointercancel']) this.box.addEventListener(t, () => (from = null));
    this.tab.append(icon('up'));
    this.tab.onclick = () => {
      s.buzz();
      this.used();
    };
  }

  /** One that hides itself stays for a while after each use. */
  used() {
    clearTimeout(this.timer);
    this.out = true;
    this.timer = setTimeout(() => {
      this.out = false;
      this.s.arrange();
    }, 5000);
    this.s.arrange();
  }

  draw(ui, watching) {
    this.dots.replaceChildren(...(ui?.displays ?? []).map((d) => el('i', { class: d.current ? 'on' : '' })));
    for (const b of this.box.querySelectorAll('button')) b.disabled = !ui || (watching && b.dataset.do !== 'panel');
  }

  /** `on`: there is one at all; `open`: its panel is. Whether it is out. */
  place(on, open) {
    const out = on && (!this.s.hides() || this.out || open);
    this.box.hidden = !on;
    this.box.classList.toggle('away', !out);
    this.box.inert = !out;
    this.box.querySelector('[data-do=panel]').setAttribute('aria-expanded', open);
    this.tab.hidden = !on || out;
    return out;
  }
}
