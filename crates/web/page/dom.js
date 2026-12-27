// Building the page: elements, icons, messages.

export const $ = (id) => document.getElementById(id);

export function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === 'class') e.className = v;
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k in e) e[k] = v;
    else e.setAttribute(k, v);
  }
  e.append(...children.filter((c) => c != null && c !== false));
  return e;
}

/** Drawn with a line, 24×24. The names in the menus are session_ui::Icon's. */
const ICONS = {
  display: 'M3.5 5h17v11h-17zM8.5 20h7M12 16v4',
  next_display: 'M3 5h12v9H3zM18 9h3v10H9v-2',
  quality: 'M4 5h16v14H4zM4 16l5-5 4 4 2.5-2.5L20 17M15.5 9.2h.01',
  audio: 'M4 9.5h3.5L12 5.5v13l-4.5-4H4zM15.5 9a4.5 4.5 0 0 1 0 6M18.2 6.5a8 8 0 0 1 0 11',
  audio_off: 'M4 9.5h3.5L12 5.5v13l-4.5-4H4zM16 9.5l5 5M21 9.5l-5 5',
  security: 'M12 3.5l7 2.5v5.5c0 4.3-2.9 7.6-7 9-4.1-1.4-7-4.7-7-9V6zM9 12l2.2 2.2 4-4.2',
  seen: 'M12 3.5l7 2.5v5.5c0 4.3-2.9 7.6-7 9-4.1-1.4-7-4.7-7-9V6zM12 8.5v4M12 15.6h.01',
  devices: 'M3 7h18v10H3zM6.5 10.4h.01M10 10.4h.01M13.5 10.4h.01M17 10.4h.01M8 13.8h8',
  tools: 'M4 8h16v11H4zM9 8V5.5h6V8M4 13h16M12 12v2',
  more: 'M5.5 12h.01M12 12h.01M18.5 12h.01',
  fullscreen: 'M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5',
  exit_fullscreen: 'M9 4v5H4M20 9h-5V4M15 20v-5h5M4 15h5v5',
  disconnect: 'M12 4v8M7.2 7.2a7 7 0 1 0 9.6 0',
  center: 'M4 7h9M17 7h3M4 12h3M11 12h9M4 17h9M17 17h3M15 5v4M9 10v4M15 15v4',
  desktop: 'M3 5h18v14H3zM7.5 16h9',
  windows: 'M3.5 5h7.5v6H3.5zM13.5 5h7v6h-7zM3.5 13.5H11v5.5H3.5zM13.5 13.5h7v5.5h-7z',
  rotate: 'M3.5 10h17v9h-17zM7 5.5h8a2 2 0 0 1 2 2M9.5 3L7 5.5 9.5 8',
  refresh: 'M20 11a8 8 0 1 0-2.3 6.3M20 5v6h-6',
  eye: 'M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12zM12 9.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6z',
  fill: 'M13.5 10.5L20 4M15 4h5v5M10.5 13.5L4 20M9 20H4v-5',
  whole: 'M20 4l-6 6M14 5v5h5M4 20l6-6M10 19v-5H5',
  paste: 'M6 5h12v16H6zM9 3.5h6v3H9zM9 11h6M9 15h4',
  back: 'M15 5l-7 7 7 7',
  forward: 'M9 5l7 7-7 7',
  up: 'M5 15l7-7 7 7',
  hide_keyboard: 'M3 4h18v10H3zM6.5 7.6h.01M10 7.6h.01M13.5 7.6h.01M17 7.6h.01M8.5 10.8h7M9 17.5l3 3 3-3',
  close: 'M6 6l12 12M18 6L6 18',
  check: 'M5 12.5l4.5 4.5L19 7.5',
  folder: 'M3 6h6l2 2.5h10V19H3z',
  file: 'M6 3.5h8l4 4v13H6zM14 3.5v4h4',
  drive: 'M3 13l3-8h12l3 8v6H3zM3 13h18M17 16h.01',
};

export function icon(name) {
  const NS = 'http://www.w3.org/2000/svg', s = document.createElementNS(NS, 'svg'), p = document.createElementNS(NS, 'path');
  s.setAttribute('viewBox', '0 0 24 24');
  s.setAttribute('class', `icon ${name}`);
  s.setAttribute('aria-hidden', 'true');
  p.setAttribute('d', ICONS[name] ?? '');
  s.append(p);
  return s;
}

/** `action`: {label, run}. */
export function toast(text, action, ms = action ? 15000 : 3500) {
  const all = $('toasts'), t = el('div', { class: 'toast' }, el('span', {}, text));
  if (action) {
    t.append(el('button', { onclick: () => {
      t.remove();
      action.run();
    } }, action.label));
  }
  all.append(t);
  while (all.children.length > 3) all.firstChild.remove();
  setTimeout(() => t.remove(), ms);
  return t;
}
